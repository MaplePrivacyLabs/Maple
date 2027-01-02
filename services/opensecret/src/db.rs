use crate::auth_sessions::{RevocationReason, SessionCategory};
use crate::models::account_deletion::{
    AccountDeletionError, AccountDeletionRequest, NewAccountDeletionRequest,
};
use crate::models::app_data_migrations::{
    AppDataMigration, AppDataMigrationError, NewAppDataMigration,
};
use crate::models::auth_sessions::{
    AuthSessionRow, ManagedHostRefreshOutcome, NewAuthSessionRow, PasswordResetRevocationMode,
    RevokeAnySessionOutcome, RevokeOtherSessionsOutcome, RevokeSessionOutcome, UserRefreshOutcome,
    UserSessionIssuanceGuard, VerifiedCallerUserSession,
};
use crate::models::enclave_secrets::{EnclaveSecret, EnclaveSecretError, NewEnclaveSecret};
use crate::models::invite_codes::{InviteCode, InviteCodeError, NewInviteCode};
use crate::models::oauth::{
    NewOAuthProvider, NewUserOAuthConnection, OAuthError, OAuthProvider, UserOAuthConnection,
};
use crate::models::org_memberships::NewOrgMembership;
use crate::models::org_memberships::{OrgMembership, OrgMembershipError, OrgMembershipWithUser};
use crate::models::org_project_secrets::{
    NewOrgProjectSecret, OrgProjectSecret, OrgProjectSecretError, SecretMetadata,
};
use crate::models::org_projects::{NewOrgProject, OrgProject, OrgProjectError};
use crate::models::orgs::{NewOrg, Org, OrgError};
use crate::models::password_reset::{
    NewPasswordResetRequest, PasswordResetError, PasswordResetRequest,
};
use crate::models::platform_email_verification::{
    NewPlatformEmailVerification, PlatformEmailVerification, PlatformEmailVerificationError,
};
use crate::models::platform_invite_codes::{PlatformInviteCode, PlatformInviteCodeError};
use crate::models::platform_password_reset::{
    NewPlatformPasswordResetRequest, PlatformPasswordResetError, PlatformPasswordResetRequest,
};
use crate::models::platform_users::{NewPlatformUser, PlatformUser, PlatformUserError};
use crate::models::project_settings::OAuthSettings;
use crate::models::project_settings::{
    EmailSettings, NewProjectSetting, ProjectSetting, ProjectSettingError, SettingCategory,
};
use crate::models::response_compaction::{
    CompactionCheckpoint, CompactionError, CompactionMarkerMetadata, CompactionPublishResult,
    CompactionSnapshot, ContextItemKey, NewCompactionCheckpoint,
};
use crate::models::responses::{
    select_bounded_page_ids, validate_conversation_project_limit, validate_user_instruction_limit,
    AssistantMessage, BoundedPage, Conversation, ConversationProject, ConversationProjectFilter,
    NewAssistantMessage, NewConversation, NewConversationProject, NewReasoningItem, NewResponse,
    NewToolCall, NewToolOutput, NewUserInstruction, NewUserMessage, PersistedResponseWithToolItems,
    ProjectInstructionUpdate, RawThreadMessage, ReasoningItem, Response, ResponseStatus,
    ResponsesError, ToolCall, ToolOutput, UserInstruction, UserMessage,
};
use crate::models::schema::users;
use crate::models::token_usage::{NewTokenUsage, TokenUsage, TokenUsageError};
use crate::models::user_api_keys::{NewUserApiKey, UserApiKey, UserApiKeyError};
use crate::models::user_passkeys::{
    find_matching_passkey, NewUserPasskey, UserPasskey, UserPasskeyError,
};
use crate::models::user_seed_wrappings::{
    get_candidates_for_user_and_kind, NewUserSeedWrapping, SeedWrapCandidate, SeedWrapReference,
    UserSeedWrapping, UserSeedWrappingError,
};
use crate::models::users::{NewUser, User, UserError};
use crate::models::{
    email_verification::{EmailVerification, EmailVerificationError, NewEmailVerification},
    org_memberships::OrgRole,
};
use crate::passkeys::{checked_stored_public_key, StepUpGrant};
use crate::seed_wrapping::{
    compute_password_passkey_auth_binding, decrypt_seed_v1, new_password_passkey_seed_wrapping,
    passkey_credential_lookup_hash, AuthBinding, CredentialKind, SEED_WRAP_VERSION_V1,
};
use chrono::{DateTime, Utc};
use diesel::{
    pg::PgConnection,
    r2d2::{ConnectionManager, Pool},
};
use diesel::{Connection, ExpressionMethods, QueryDsl, RunQueryDsl};
use std::sync::Arc;
use tracing::{debug, error, info};
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Debug, thiserror::Error)]
pub enum DBError {
    #[error("Database connection error")]
    ConnectionError,
    #[error("Database query error: {0}")]
    QueryError(#[from] diesel::result::Error),
    #[error("User error: {0}")]
    UserError(#[from] UserError),
    #[error("User not found")]
    UserNotFound,
    #[error("Enclave secret error: {0}")]
    EnclaveSecretError(#[from] EnclaveSecretError),
    #[error("Email verification error: {0}")]
    EmailVerificationError(#[from] EmailVerificationError),
    #[error("Email verification not found")]
    EmailVerificationNotFound,
    #[error("Password reset error: {0}")]
    PasswordResetError(#[from] PasswordResetError),
    #[error("Password reset request not found")]
    PasswordResetRequestNotFound,
    #[error("Account deletion error: {0}")]
    AccountDeletionError(#[from] AccountDeletionError),
    #[error("Account deletion request not found")]
    AccountDeletionRequestNotFound,
    #[error("Encryption error: {0}")]
    EncryptionError(#[from] crate::encrypt::EncryptError),
    #[error("OAuth error: {0}")]
    OAuthError(#[from] OAuthError),
    #[error("Token usage error: {0}")]
    TokenUsageError(#[from] TokenUsageError),
    #[error("User API key error: {0}")]
    UserApiKeyError(#[from] UserApiKeyError),
    #[error("Org error: {0}")]
    OrgError(#[from] OrgError),
    #[error("Org not found")]
    OrgNotFound,
    #[error("Org project error: {0}")]
    OrgProjectError(#[from] OrgProjectError),
    #[error("Org project not found")]
    OrgProjectNotFound,
    #[error("Org project secret error: {0}")]
    OrgProjectSecretError(#[from] OrgProjectSecretError),
    #[error("Org project secret not found")]
    OrgProjectSecretNotFound,
    #[error("Invite code error: {0}")]
    InviteCodeError(#[from] InviteCodeError),
    #[error("Invite code not found")]
    InviteCodeNotFound,
    #[error("Platform invite code error: {0}")]
    PlatformInviteCodeError(#[from] PlatformInviteCodeError),
    #[error("Platform invite code not found")]
    PlatformInviteCodeNotFound,
    #[error("Invalid invite code")]
    InvalidInviteCode,
    #[error("Platform user error: {0}")]
    PlatformUserError(#[from] PlatformUserError),
    #[error("Platform user not found")]
    PlatformUserNotFound,
    #[error("Platform email verification error: {0}")]
    PlatformEmailVerificationError(#[from] PlatformEmailVerificationError),
    #[error("Platform email verification not found")]
    PlatformEmailVerificationNotFound,
    #[error("Platform password reset error: {0}")]
    PlatformPasswordResetError(#[from] PlatformPasswordResetError),
    #[error("Platform password reset request not found")]
    PlatformPasswordResetRequestNotFound,
    #[error("Org membership error: {0}")]
    OrgMembershipError(#[from] OrgMembershipError),
    #[error("Org membership not found")]
    OrgMembershipNotFound,
    #[error("Project setting error: {0}")]
    ProjectSettingError(#[from] ProjectSettingError),
    #[error("Project setting not found")]
    ProjectSettingNotFound,
    #[error("Responses API error: {0}")]
    ResponsesError(#[from] crate::models::responses::ResponsesError),
    #[error("Responses compaction error: {0}")]
    CompactionError(#[from] CompactionError),
    #[error("User seed wrapping error: {0}")]
    UserSeedWrappingError(#[from] UserSeedWrappingError),
    #[error("User passkey error: {0}")]
    UserPasskeyError(#[from] UserPasskeyError),
    #[error("App data migration error: {0}")]
    AppDataMigrationError(#[from] AppDataMigrationError),
    #[error("Credential state changed during update")]
    StaleCredentialState,
    #[error("Password reset would complete without tokens for a client that cannot handle it")]
    TokenlessResetNotAllowed,
    #[error("Remote enrollment capacity reached")]
    RemoteEnrollmentCapacity,
    #[error("Remote enrollment forbidden for this host key")]
    RemoteEnrollmentForbidden,
    #[error("Auth session capacity reached")]
    AuthSessionCapacity,
    #[error("Auth session already exists")]
    AuthSessionAlreadyExists,
    #[error("Auth session state is invalid or revoked")]
    InvalidSessionState,
    #[error("Database operation deadline exceeded")]
    DeadlineExceeded,
}

impl DBError {
    /// True for PostgreSQL serialization failures (`40001`) and deadlocks
    /// (`40P01`). These say nothing about the caller's credentials, so routes
    /// report them as a retryable conflict rather than an auth failure.
    pub fn is_retryable_conflict(&self) -> bool {
        let diesel_err = match self {
            DBError::QueryError(e) => e,
            DBError::UserPasskeyError(UserPasskeyError::DatabaseError(e)) => e,
            DBError::UserSeedWrappingError(UserSeedWrappingError::DatabaseError(e)) => e,
            DBError::UserError(UserError::DatabaseError(e)) => e,
            DBError::PasswordResetError(PasswordResetError::DatabaseError(e)) => e,
            _ => return false,
        };
        match diesel_err {
            diesel::result::Error::DatabaseError(
                diesel::result::DatabaseErrorKind::SerializationFailure,
                _,
            ) => true,
            diesel::result::Error::DatabaseError(_, info) => {
                info.message().contains("deadlock detected")
            }
            _ => false,
        }
    }

    /// True when a bounded database deadline, pool checkout timeout, or
    /// PostgreSQL `lock_timeout` / `statement_timeout` fired.
    pub fn is_timeout(&self) -> bool {
        if matches!(self, DBError::DeadlineExceeded) {
            return true;
        }
        let diesel_err = match self {
            DBError::QueryError(e) => e,
            DBError::UserPasskeyError(UserPasskeyError::DatabaseError(e)) => e,
            DBError::UserSeedWrappingError(UserSeedWrappingError::DatabaseError(e)) => e,
            DBError::UserError(UserError::DatabaseError(e)) => e,
            DBError::PasswordResetError(PasswordResetError::DatabaseError(e)) => e,
            _ => return false,
        };
        match diesel_err {
            diesel::result::Error::DatabaseError(_, info) => {
                let message = info.message();
                message.contains("lock timeout") || message.contains("statement timeout")
            }
            _ => false,
        }
    }
}

pub(crate) type MonotonicClock = Arc<dyn Fn() -> std::time::Instant + Send + Sync>;

pub(crate) const FIRST_ENROLLMENT_TOTAL_DEADLINE: std::time::Duration =
    std::time::Duration::from_secs(10);
pub(crate) const FIRST_ENROLLMENT_MAX_PHASE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(5);
pub(crate) const FIRST_ENROLLMENT_FLAG_LOOKUP_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(2);

#[derive(Clone)]
pub(crate) struct FirstEnrollmentBudgetConfig {
    pub(crate) total_deadline: std::time::Duration,
    pub(crate) max_phase_timeout: std::time::Duration,
    pub(crate) flag_lookup_timeout: std::time::Duration,
    pub(crate) clock: MonotonicClock,
}

impl Default for FirstEnrollmentBudgetConfig {
    fn default() -> Self {
        Self {
            total_deadline: FIRST_ENROLLMENT_TOTAL_DEADLINE,
            max_phase_timeout: FIRST_ENROLLMENT_MAX_PHASE_TIMEOUT,
            flag_lookup_timeout: FIRST_ENROLLMENT_FLAG_LOOKUP_TIMEOUT,
            clock: Arc::new(std::time::Instant::now),
        }
    }
}

/// Cumulative monotonic execution budget shared across the uncached `os-flags`
/// lookup, bounded pool checkout, every SQL phase, and the final pre-`COMMIT`
/// check of first passkey enrollment.
#[derive(Clone)]
pub struct FirstEnrollmentBudget {
    deadline: std::time::Instant,
    max_phase_timeout: std::time::Duration,
    flag_lookup_timeout: std::time::Duration,
    clock: MonotonicClock,
}

impl FirstEnrollmentBudget {
    pub(crate) fn start(config: &FirstEnrollmentBudgetConfig) -> Self {
        let now = (config.clock)();
        Self {
            deadline: now + config.total_deadline,
            max_phase_timeout: config.max_phase_timeout,
            flag_lookup_timeout: config.flag_lookup_timeout,
            clock: Arc::clone(&config.clock),
        }
    }

    #[cfg(test)]
    pub(crate) fn default_now() -> Self {
        Self::start(&FirstEnrollmentBudgetConfig::default())
    }

    pub(crate) fn remaining(&self) -> std::time::Duration {
        self.deadline.saturating_duration_since((self.clock)())
    }

    pub(crate) fn flag_lookup_timeout(&self) -> Option<std::time::Duration> {
        let remaining = self.remaining();
        (!remaining.is_zero()).then(|| remaining.min(self.flag_lookup_timeout))
    }

    pub(crate) fn phase_timeout(&self) -> Option<std::time::Duration> {
        let remaining = self.remaining();
        (!remaining.is_zero()).then(|| remaining.min(self.max_phase_timeout))
    }
}

fn apply_phase_timeouts_in_tx(
    conn: &mut PgConnection,
    budget: &FirstEnrollmentBudget,
) -> Result<(), DBError> {
    let Some(phase_timeout) = budget.phase_timeout() else {
        return Err(DBError::DeadlineExceeded);
    };
    // PostgreSQL treats 0ms as an unbounded timeout, so clamp any positive
    // sub-millisecond remainder to 1ms while staying within PostgreSQL's int4
    // millisecond GUC ceiling.
    let max_pg_timeout_ms = i32::MAX as u64;
    let timeout_ms = u64::try_from(phase_timeout.as_millis())
        .unwrap_or(max_pg_timeout_ms)
        .clamp(1, max_pg_timeout_ms);
    diesel::sql_query(format!("SET LOCAL lock_timeout = '{timeout_ms}ms'")).execute(conn)?;
    diesel::sql_query(format!("SET LOCAL statement_timeout = '{timeout_ms}ms'")).execute(conn)?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeletePasskeyOutcome {
    pub remaining_passkeys: usize,
    pub revoked_sessions: u64,
    /// Whether the deletion revoked the caller's own durable session.
    pub current_session_revoked: bool,
}

/// The seed opened by the signed session anchors the step-up proof.
pub struct PasskeyStepUpProof<'a> {
    pub(crate) grant: &'a StepUpGrant,
    pub(crate) enclave_key: &'a [u8],
    pub(crate) seed: &'a [u8],
    /// Deployment the grant's caller session is bound to.
    pub(crate) deployment: &'a str,
}

/// A validated passkey rename committed after locking `users FOR UPDATE` and
/// confirming the caller's durable session and account passkey inventory.
pub struct PasskeyRenameCommit<'a> {
    pub user_id: Uuid,
    pub project_id: i32,
    pub caller_session_id: Uuid,
    pub passkey_id: Uuid,
    pub new_label: &'a str,
}

/// A verified WebAuthn assertion whose usage metadata and resulting
/// authorization commit in one transaction with the credential snapshot the
/// ceremony authenticated against.
pub struct PasskeyAssertionCommit<'a> {
    pub user_id: Uuid,
    pub project_id: i32,
    pub expected_password_enc: &'a [u8],
    pub passkey_id: Uuid,
    pub credential_lookup_hash: &'a [u8; 32],
    pub sign_count: u32,
    pub asserted_backup_eligible: bool,
    pub backup_state: bool,
}

/// What a committed passkey assertion authorizes.
pub enum PasskeyAssertionPurpose<'a> {
    /// `/login/v2`: insert the new durable session in the same transaction.
    Login { new_session: &'a NewAuthSessionRow },
    /// Step-up: the caller's durable session must still be active and the
    /// locked `email` unchanged. The grant itself lives in enclave memory and
    /// is only minted after this commit succeeds.
    StepUp {
        caller_session_id: Uuid,
        expected_email: Option<&'a str>,
    },
}

pub enum RecoveryResetWrapping<'a> {
    Password(NewUserSeedWrapping),
    PreservePasskeys {
        seed: &'a [u8],
        new_verifier: &'a str,
    },
    RecoverPasskeys {
        seed: &'a [u8],
        new_wrapping: NewUserSeedWrapping,
    },
}

/// How a 2FA account's stored passkey state diverged from the strict 1:1
/// bijection between `user_passkeys` rows and v1 `password_passkey` wraps
/// (the composite wrap commits to the password verifier and the passkey
/// public key, so the two stores must agree). Every variant fails closed.
#[derive(Debug)]
pub(crate) enum PasskeyStateDivergence {
    /// A standalone `password` wrap survived alongside passkey 2FA state.
    MixedPasswordWrap,
    /// `user_passkeys` rows and `password_passkey` wraps do not pair 1:1.
    CountMismatch,
    /// The wrap set is missing v1 lookup hashes for the enrolled passkeys.
    MissingV1LookupHash,
    /// A `user_passkeys` row belongs to a different project than the account.
    WrongProject,
    /// A `user_passkeys` row has no matching `password_passkey` wrap.
    UnmatchedPasskey,
    /// A `password_passkey` wrap has no matching `user_passkeys` row.
    OrphanWrap,
}

/// Validates the strict 1:1 bijection between a 2FA account's `user_passkeys`
/// rows and its v1 `password_passkey` seed wraps, given the rows already read
/// from the database. Shared by the in-transaction credential mutations and
/// the request-time account-state inspection so the invariant cannot drift
/// between them. Accounts with no passkey state at all are valid here only
/// when `passkeys` and `passkey_wraps` are empty and `has_password_wrap` is
/// the single-factor password wrap; callers decide that case before calling.
pub(crate) fn verify_passkey_wrap_bijection(
    user_id: Uuid,
    project_id: i32,
    enclave_key: &[u8],
    passkeys: &[UserPasskey],
    passkey_wraps: &[SeedWrapReference],
    has_password_wrap: bool,
) -> Result<(), PasskeyStateDivergence> {
    use std::collections::HashSet;

    if has_password_wrap {
        return Err(PasskeyStateDivergence::MixedPasswordWrap);
    }

    if passkeys.is_empty() || passkeys.len() != passkey_wraps.len() {
        return Err(PasskeyStateDivergence::CountMismatch);
    }

    let mut remaining_wrap_hashes: HashSet<&[u8]> = passkey_wraps
        .iter()
        .filter(|wrap| wrap.wrapping_version == SEED_WRAP_VERSION_V1)
        .map(|wrap| wrap.credential_lookup_hash.as_slice())
        .collect();
    if remaining_wrap_hashes.len() != passkeys.len() {
        return Err(PasskeyStateDivergence::MissingV1LookupHash);
    }

    for passkey in passkeys {
        if passkey.project_id != project_id {
            return Err(PasskeyStateDivergence::WrongProject);
        }
        let expected_lookup = passkey_credential_lookup_hash(
            enclave_key,
            project_id,
            user_id,
            &passkey.rp_id,
            &passkey.credential_id,
        )
        .map_err(|_| PasskeyStateDivergence::UnmatchedPasskey)?;
        if !remaining_wrap_hashes.remove(expected_lookup.as_bytes().as_slice()) {
            return Err(PasskeyStateDivergence::UnmatchedPasskey);
        }
    }

    if !remaining_wrap_hashes.is_empty() {
        return Err(PasskeyStateDivergence::OrphanWrap);
    }

    Ok(())
}

/// Locks the owning `users` row `FOR UPDATE` for a passkey login and
/// re-checks the password snapshot the login challenge verified. Login has no
/// caller session and maps every mismatch to `StaleCredentialState`.
fn lock_user_for_passkey_login_in_tx(
    conn: &mut PgConnection,
    user_id: Uuid,
    project_id: i32,
    expected_password_enc: &[u8],
) -> Result<User, DBError> {
    use diesel::OptionalExtension;

    let locked_user = users::table
        .filter(users::uuid.eq(user_id))
        .for_update()
        .first::<User>(conn)
        .optional()?
        .ok_or(DBError::StaleCredentialState)?;
    if locked_user.project_id != project_id
        || locked_user.password_enc.as_deref() != Some(expected_password_enc)
    {
        return Err(DBError::StaleCredentialState);
    }
    Ok(locked_user)
}

/// Locks the owning `users` row `FOR UPDATE` first, verifies that the caller's
/// durable session is still active and owned by `(user_id, project_id)` before
/// any self-revocation or credential write, and then re-checks the locked
/// `email` and `password_enc` CAS snapshot.
///
/// Checking caller session validity before credential CAS ensures a revoked
/// caller always fails with `InvalidSessionState` (401) rather than observing
/// concurrent credential-state changes via `StaleCredentialState` (409), while
/// preserving the `users -> auth_sessions` lock hierarchy.
#[allow(clippy::too_many_arguments)]
fn lock_user_and_verify_caller_for_passkey_change_in_tx(
    conn: &mut PgConnection,
    user_id: Uuid,
    project_id: i32,
    caller_session_id: Uuid,
    expected_email: Option<&str>,
    expected_password_enc: &[u8],
    deployment: &str,
    enclave_key: &[u8],
    now: i64,
) -> Result<(User, VerifiedCallerUserSession), DBError> {
    use diesel::OptionalExtension;

    let locked_user = users::table
        .filter(users::uuid.eq(user_id))
        .for_update()
        .first::<User>(conn)
        .optional()?
        .ok_or(DBError::UserNotFound)?;

    if locked_user.project_id != project_id {
        return Err(DBError::InvalidSessionState);
    }

    let verified_caller = AuthSessionRow::verify_active_caller_user_session_in_tx(
        conn,
        caller_session_id,
        user_id,
        project_id,
        deployment,
        enclave_key,
        now,
    )?;

    if locked_user.email.as_deref() != expected_email
        || locked_user.password_enc.as_deref() != Some(expected_password_enc)
    {
        return Err(DBError::StaleCredentialState);
    }

    Ok((locked_user, verified_caller))
}

/// Verifies inside an active transaction (with the owning `users` row already
/// locked `FOR UPDATE`) that a 2FA-enabled account has zero standalone
/// `password` wraps and a strict 1:1 bijection between `user_passkeys` rows
/// and v1 `password_passkey` wraps.
fn verify_passkey_bijection_in_tx(
    conn: &mut PgConnection,
    user_id: Uuid,
    project_id: i32,
    enclave_key: &[u8],
) -> Result<Vec<UserPasskey>, DBError> {
    use crate::models::schema::user_seed_wrappings;

    let password_wraps: i64 = user_seed_wrappings::table
        .filter(user_seed_wrappings::user_id.eq(user_id))
        .filter(user_seed_wrappings::credential_kind.eq(CredentialKind::Password.as_str()))
        .count()
        .get_result(conn)?;
    let passkeys = UserPasskey::get_for_user(conn, user_id)?;
    let passkey_wraps = UserSeedWrapping::get_references_for_user_and_kind(
        conn,
        user_id,
        CredentialKind::PasswordPasskey.as_str(),
    )?;
    verify_passkey_wrap_bijection(
        user_id,
        project_id,
        enclave_key,
        &passkeys,
        &passkey_wraps,
        password_wraps > 0,
    )
    .map_err(|_| DBError::StaleCredentialState)?;
    Ok(passkeys)
}

/// Counts OAuth connections and OAuth seed wrappings for `user_id` inside an
/// active transaction without loading ciphertext blobs.
fn user_has_oauth_state_in_tx(conn: &mut PgConnection, user_id: Uuid) -> Result<bool, DBError> {
    use crate::models::schema::{user_oauth_connections, user_seed_wrappings};

    let oauth_connections: i64 = user_oauth_connections::table
        .filter(user_oauth_connections::user_id.eq(user_id))
        .count()
        .get_result(conn)?;
    if oauth_connections > 0 {
        return Ok(true);
    }

    let oauth_wraps: i64 = user_seed_wrappings::table
        .filter(user_seed_wrappings::user_id.eq(user_id))
        .filter(user_seed_wrappings::credential_kind.eq(CredentialKind::OAuth.as_str()))
        .count()
        .get_result(conn)?;
    Ok(oauth_wraps > 0)
}

/// Verifies inside an active transaction (with the owning `users` row locked
/// `FOR UPDATE`) that the account has zero passkey state: no `user_passkeys`
/// rows and no `password_passkey` wraps. Counts only, so it never reads
/// `seed_enc` ciphertext.
fn passkey_state_exists_in_tx(conn: &mut PgConnection, user_id: Uuid) -> Result<bool, DBError> {
    let passkeys = UserPasskey::count_for_user(conn, user_id)?;
    let passkey_wraps = UserSeedWrapping::count_for_user_and_kind(
        conn,
        user_id,
        CredentialKind::PasswordPasskey.as_str(),
    )?;
    Ok(passkeys != 0 || passkey_wraps != 0)
}

pub(crate) fn require_no_passkey_state_in_tx(
    conn: &mut PgConnection,
    user_id: Uuid,
) -> Result<(), DBError> {
    if passkey_state_exists_in_tx(conn, user_id)? {
        return Err(DBError::StaleCredentialState);
    }
    Ok(())
}

fn verify_passkey_seeds_in_tx(
    conn: &mut PgConnection,
    user: &User,
    enclave_key: &[u8],
    old_verifier: &str,
    expected_seed: &[u8],
) -> Result<Vec<UserPasskey>, DBError> {
    let passkeys = verify_passkey_bijection_in_tx(conn, user.uuid, user.project_id, enclave_key)?;
    let (identifier_kind, identifier) = crate::AppState::password_login_identifier_for_user(user);
    for passkey in &passkeys {
        checked_stored_public_key(passkey).map_err(|_| DBError::StaleCredentialState)?;
        let facts = passkey.password_facts(identifier_kind, &identifier, old_verifier);
        let binding =
            compute_password_passkey_auth_binding(enclave_key, user.project_id, user.uuid, &facts)
                .map_err(|_| DBError::StaleCredentialState)?;
        let lookup = passkey_credential_lookup_hash(
            enclave_key,
            user.project_id,
            user.uuid,
            &passkey.rp_id,
            &passkey.credential_id,
        )
        .map_err(|_| DBError::StaleCredentialState)?;
        let wrap = UserSeedWrapping::get_by_credential(
            conn,
            user.uuid,
            CredentialKind::PasswordPasskey.as_str(),
            lookup.as_bytes(),
            SEED_WRAP_VERSION_V1,
        )?
        .ok_or(DBError::StaleCredentialState)?;
        let seed = Zeroizing::new(
            decrypt_seed_v1(
                enclave_key,
                &wrap.seed_enc,
                user.uuid,
                user.project_id,
                CredentialKind::PasswordPasskey,
                &binding,
            )
            .map_err(|_| DBError::StaleCredentialState)?,
        );
        if seed.as_slice() != expected_seed {
            return Err(DBError::StaleCredentialState);
        }
    }
    Ok(passkeys)
}

/// The step-up grant's own passkey plus every enrolled passkey, all verified
/// against their sealed wraps inside the caller's transaction.
struct VerifiedStepUpPasskeys {
    grant_passkey: UserPasskey,
    all_passkeys: Vec<UserPasskey>,
}

fn verify_passkey_step_up_in_tx(
    conn: &mut PgConnection,
    user: &User,
    proof: &PasskeyStepUpProof<'_>,
) -> Result<VerifiedStepUpPasskeys, DBError> {
    let grant = proof.grant;
    if grant.user_id != user.uuid
        || grant.project_id != user.project_id
        || user.email.as_deref() != grant.expected_email.as_deref()
        || user.password_enc.as_deref() != Some(grant.expected_password_enc.as_slice())
    {
        return Err(DBError::StaleCredentialState);
    }

    let all_passkeys = verify_passkey_seeds_in_tx(
        conn,
        user,
        proof.enclave_key,
        &grant.verified_password_verifier,
        proof.seed,
    )?;
    let grant_passkey = find_matching_passkey(
        &all_passkeys,
        user.uuid,
        user.project_id,
        proof.enclave_key,
        grant.passkey_id,
        &grant.credential_lookup_hash,
    )
    .map_err(|_| DBError::StaleCredentialState)?
    .cloned()
    .ok_or(DBError::StaleCredentialState)?;
    Ok(VerifiedStepUpPasskeys {
        grant_passkey,
        all_passkeys,
    })
}

fn replace_passkey_wrappings_in_tx(
    conn: &mut PgConnection,
    user: &User,
    passkeys: &[UserPasskey],
    enclave_key: &[u8],
    new_verifier: &str,
    seed: &[u8],
) -> Result<(), DBError> {
    let (identifier_kind, identifier) = crate::AppState::password_login_identifier_for_user(user);
    UserSeedWrapping::delete_for_user_and_kind(
        conn,
        user.uuid,
        CredentialKind::PasswordPasskey.as_str(),
    )?;
    for passkey in passkeys {
        let facts = passkey.password_facts(identifier_kind, &identifier, new_verifier);
        new_password_passkey_seed_wrapping(enclave_key, user, &facts, seed)?.insert(conn)?;
    }
    Ok(())
}

fn verify_reset_passkey_seeds_in_tx(
    conn: &mut PgConnection,
    user: &User,
    enclave_key: &[u8],
    seed: &[u8],
) -> Result<Vec<UserPasskey>, DBError> {
    let encrypted_verifier = user
        .password_enc
        .as_deref()
        .ok_or(DBError::StaleCredentialState)?;
    let key =
        secp256k1::SecretKey::from_slice(enclave_key).map_err(|_| DBError::StaleCredentialState)?;
    let old_verifier = Zeroizing::new(
        crate::encrypt::decrypt_with_key(&key, encrypted_verifier)
            .map_err(|_| DBError::StaleCredentialState)?,
    );
    let old_verifier =
        std::str::from_utf8(&old_verifier).map_err(|_| DBError::StaleCredentialState)?;
    verify_passkey_seeds_in_tx(conn, user, enclave_key, old_verifier, seed)
}

#[allow(dead_code)]
pub trait DBConnection {
    fn get_auth_session(&self, session_id: Uuid) -> Result<Option<AuthSessionRow>, DBError>;
    fn list_auth_sessions_by_host_public_key(
        &self,
        host_public_key: &str,
    ) -> Result<Vec<AuthSessionRow>, DBError>;
    fn bump_legacy_tokens_revoked_before(&self, user_id: Uuid, cutoff: i64) -> Result<(), DBError>;
    fn list_auth_sessions_for_user(
        &self,
        user_id: Uuid,
        category: SessionCategory,
        now: i64,
    ) -> Result<Vec<AuthSessionRow>, DBError>;
    fn list_all_auth_sessions_for_user(
        &self,
        user_id: Uuid,
        now: i64,
    ) -> Result<Vec<AuthSessionRow>, DBError>;
    #[allow(clippy::too_many_arguments)]
    fn insert_user_auth_session(
        &self,
        deployment: &str,
        enclave_key: &[u8],
        row: &NewAuthSessionRow,
        guard: UserSessionIssuanceGuard,
        now: i64,
    ) -> Result<AuthSessionRow, DBError>;
    #[allow(clippy::too_many_arguments)]
    fn redeem_managed_host_auth_session(
        &self,
        issuing_user_sid: Uuid,
        user_id: Uuid,
        expected_project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        new_row: &NewAuthSessionRow,
        now: i64,
    ) -> Result<AuthSessionRow, DBError>;
    #[allow(clippy::too_many_arguments)]
    fn refresh_user_auth_session(
        &self,
        session_id: Uuid,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        presented_refresh_jti: Uuid,
        new_refresh_jti: Uuid,
        refresh_ttl_secs: i64,
        now: i64,
    ) -> Result<UserRefreshOutcome, DBError>;
    #[allow(clippy::too_many_arguments)]
    fn refresh_managed_host_auth_session(
        &self,
        session_id: Uuid,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        expected_host_public_key: &str,
        presented_refresh_jti: Uuid,
        new_refresh_jti: Uuid,
        now: i64,
    ) -> Result<ManagedHostRefreshOutcome, DBError>;
    #[allow(clippy::too_many_arguments)]
    fn revoke_auth_session(
        &self,
        session_id: Uuid,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        expected_category: SessionCategory,
        reason: RevocationReason,
        now: i64,
    ) -> Result<RevokeSessionOutcome, DBError>;
    #[allow(clippy::too_many_arguments)]
    fn revoke_any_auth_session(
        &self,
        session_id: Uuid,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        now: i64,
    ) -> Result<RevokeAnySessionOutcome, DBError>;
    #[allow(clippy::too_many_arguments)]
    fn revoke_other_auth_sessions(
        &self,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        preserve_session_id: Option<Uuid>,
        include_managed_hosts: bool,
        now: i64,
    ) -> Result<RevokeOtherSessionsOutcome, DBError>;
    fn remote_relay_candidates(
        &self,
        endpoint: &str,
    ) -> Result<Vec<crate::models::remote_enrollment::Record>, DBError>;
    fn put_remote_enrollment(
        &self,
        record: crate::models::remote_enrollment::Record,
        now: i64,
    ) -> Result<crate::models::remote_enrollment::Record, DBError>;
    fn put_remote_enrollment_guarded(
        &self,
        record: crate::models::remote_enrollment::Record,
        now: i64,
        managed_host_session_id: Option<Uuid>,
        deployment: &str,
        enclave_key: &[u8],
    ) -> Result<crate::models::remote_enrollment::Record, DBError>;
    fn delete_remote_enrollment_unchanged(
        &self,
        record: &crate::models::remote_enrollment::Record,
    ) -> Result<(), DBError>;
    fn get_remote_enrollment(
        &self,
        user: Uuid,
        kind: &str,
        id: &str,
    ) -> Result<Option<crate::models::remote_enrollment::Record>, DBError>;
    fn list_remote_enrollment(
        &self,
        user: Uuid,
        kind: &str,
    ) -> Result<Vec<crate::models::remote_enrollment::Record>, DBError>;
    fn create_user(&self, new_user: NewUser) -> Result<User, DBError>;
    fn get_user_by_uuid(&self, uuid: Uuid) -> Result<User, DBError>;
    fn get_user_by_email(&self, email: String, project_id: i32) -> Result<User, DBError>;
    fn create_user_seed_wrapping(
        &self,
        new_wrapping: NewUserSeedWrapping,
    ) -> Result<UserSeedWrapping, DBError>;
    fn upsert_user_seed_wrapping(
        &self,
        new_wrapping: NewUserSeedWrapping,
    ) -> Result<UserSeedWrapping, DBError>;
    /// Lists the seed envelopes a credential kind could still unwrap, with
    /// the lookup hash deliberately excluded from the read.
    fn get_seed_wrap_candidates_for_user_and_kind(
        &self,
        user_id: Uuid,
        credential_kind: &str,
    ) -> Result<Vec<SeedWrapCandidate>, DBError>;
    /// Lists full stored wrap rows for one user and kind. Test and
    /// maintenance inspection only: unwrapping must go through
    /// [`DBConnection::get_seed_wrap_candidates_for_user_and_kind`], which
    /// never reads the lookup hash, and existence decisions must go through
    /// the count queries. Rows violating the storage bounds are excluded
    /// rather than returned, and the cap fails closed.
    #[cfg(test)]
    fn get_user_seed_wrappings_for_user_and_kind(
        &self,
        user_id: Uuid,
        credential_kind: &str,
    ) -> Result<Vec<UserSeedWrapping>, DBError>;
    /// Counts the wraps of one credential kind without reading wrap data.
    fn count_user_seed_wrappings_for_user_and_kind(
        &self,
        user_id: Uuid,
        credential_kind: &str,
    ) -> Result<i64, DBError>;
    /// Loads only each wrap's bijection identity (lookup hash and wrapping
    /// version); never reads `seed_enc`.
    fn get_seed_wrap_references_for_user_and_kind(
        &self,
        user_id: Uuid,
        credential_kind: &str,
    ) -> Result<Vec<SeedWrapReference>, DBError>;
    fn get_user_seed_wrapping_by_credential(
        &self,
        user_id: Uuid,
        credential_kind: &str,
        credential_lookup_hash: &[u8],
        wrapping_version: i16,
    ) -> Result<Option<UserSeedWrapping>, DBError>;
    fn delete_user_seed_wrappings_for_user(&self, user_id: Uuid) -> Result<usize, DBError>;
    fn delete_user_seed_wrappings_for_user_and_kind(
        &self,
        user_id: Uuid,
        credential_kind: &str,
    ) -> Result<usize, DBError>;
    /// Enrolls a user's first passkey in one transaction under a cumulative
    /// execution budget: checks out a pooled connection within
    /// `remaining.min(5s)`, sets dynamic `SET LOCAL lock_timeout` and
    /// `SET LOCAL statement_timeout` before every SQL phase and right before
    /// `COMMIT`, locks `users FOR UPDATE`, verifies the caller's durable
    /// session is active before self-revocation, checks locked `email` and
    /// `password_enc`, re-checks that no OAuth links/wraps or existing
    /// passkeys/composite wraps exist, deletes the standalone `password` wrap,
    /// inserts `user_passkeys` and the composite `password_passkey` wrap,
    /// revokes all prior active `user` and `managed_work_host` sessions
    /// (`RevocationReason::PasskeyEnrolled`) and bumps
    /// `users.legacy_tokens_revoked_before`, and inserts the new durable
    /// `PasswordPasskey` session row.
    #[allow(clippy::too_many_arguments)]
    fn enroll_first_passkey_atomic(
        &self,
        user_id: Uuid,
        project_id: i32,
        caller_session_id: Uuid,
        expected_email: Option<&str>,
        expected_password_enc: &[u8],
        new_passkey: NewUserPasskey,
        new_wrapping: NewUserSeedWrapping,
        new_session_row: &NewAuthSessionRow,
        deployment: &str,
        enclave_key: &[u8],
        now: i64,
        budget: &FirstEnrollmentBudget,
    ) -> Result<UserPasskey, DBError>;
    /// Atomically enrolls a 2nd+ passkey in one transaction: locks `users`
    /// `FOR UPDATE`, verifies the caller's durable session is active, checks
    /// locked `email` and `password_enc`, re-checks zero OAuth state,
    /// re-verifies the approving passkey and every existing wrap via
    /// `verify_passkey_step_up_in_tx`, enforces the 16-passkey cap, inserts the
    /// new passkey and composite wrap, and keeps existing sessions active.
    #[allow(clippy::too_many_arguments)]
    fn enroll_additional_passkey_atomic(
        &self,
        user_id: Uuid,
        project_id: i32,
        caller_session_id: Uuid,
        expected_email: Option<&str>,
        proof: PasskeyStepUpProof<'_>,
        new_passkey: NewUserPasskey,
        new_wrapping: NewUserSeedWrapping,
        deployment: &str,
        now: i64,
    ) -> Result<UserPasskey, DBError>;
    /// Atomically deletes one passkey when at least two remain: locks `users`
    /// `FOR UPDATE`, verifies the caller's durable session is still active,
    /// CASes `email` and `password_enc`, verifies the 1:1
    /// bijection, confirms the approving passkey is still enrolled with matching
    /// authenticated `credential_lookup_hash`, verifies `count >= 2`, deletes
    /// the target `user_passkeys` row and its exact v1 `password_passkey` wrap,
    /// and selectively revokes active `user` sessions matching the target
    /// passkey's `credential_lookup_hash` with `RevocationReason::PasskeyRemoved`.
    #[allow(clippy::too_many_arguments)]
    fn delete_passkey_atomic(
        &self,
        user_id: Uuid,
        project_id: i32,
        caller_session_id: Uuid,
        expected_email: Option<&str>,
        expected_password_enc: &[u8],
        step_up_passkey_id: Uuid,
        step_up_lookup_hash: &[u8; 32],
        passkey_id: Uuid,
        expected_lookup_hash: &[u8],
        deployment: &str,
        enclave_key: &[u8],
        now: i64,
    ) -> Result<DeletePasskeyOutcome, DBError>;
    /// Atomically deletes the final passkey and disables 2FA: locks `users`
    /// `FOR UPDATE`, verifies the caller's durable session is still active,
    /// CASes `email` and `password_enc`, verifies the 1:1
    /// bijection, confirms the approving passkey is still enrolled with matching
    /// authenticated `credential_lookup_hash`, verifies `count == 1`, deletes
    /// the target `user_passkeys` row and final `password_passkey` wrap, inserts
    /// the re-sealed standalone `password` wrap, bumps
    /// `users.legacy_tokens_revoked_before`, revokes active `user` sessions
    /// with `RevocationReason::PasskeyRemoved`, and inserts the fresh durable
    /// `Password` session row. A revoked caller fails before any write.
    #[allow(clippy::too_many_arguments)]
    fn delete_last_passkey_atomic(
        &self,
        user_id: Uuid,
        project_id: i32,
        caller_session_id: Uuid,
        expected_email: Option<&str>,
        expected_password_enc: &[u8],
        step_up_passkey_id: Uuid,
        step_up_lookup_hash: &[u8; 32],
        passkey_id: Uuid,
        expected_lookup_hash: &[u8],
        new_password_wrapping: NewUserSeedWrapping,
        new_session_row: &NewAuthSessionRow,
        deployment: &str,
        enclave_key: &[u8],
        now: i64,
    ) -> Result<DeletePasskeyOutcome, DBError>;
    fn get_user_passkeys_for_user(&self, user_id: Uuid) -> Result<Vec<UserPasskey>, DBError>;
    fn get_user_passkey_by_id(
        &self,
        user_id: Uuid,
        passkey_id: Uuid,
    ) -> Result<Option<UserPasskey>, DBError>;
    fn count_user_passkeys_for_user(&self, user_id: Uuid) -> Result<i64, DBError>;
    fn update_user_passkey_label(
        &self,
        user_id: Uuid,
        passkey_id: Uuid,
        new_label: &str,
    ) -> Result<UserPasskey, DBError>;
    /// Renames a passkey in one transaction: locks `users FOR UPDATE` first,
    /// verifies the caller's durable session is still active, re-checks
    /// password-only account eligibility and passkey wrap bijection, and
    /// updates the label.
    fn rename_passkey_atomic(
        &self,
        rename: PasskeyRenameCommit<'_>,
        deployment: &str,
        enclave_key: &[u8],
        now: i64,
    ) -> Result<UserPasskey, DBError>;
    /// Commits a verified passkey assertion in one transaction: locks `users`
    /// `FOR UPDATE`, verifies the caller session for step-up, re-checks the
    /// credential snapshot and that the asserted passkey is still enrolled
    /// with the same authenticated identity, records `sign_count`,
    /// `backup_state`, and `last_used_at`, and for login inserts the new
    /// durable session. Any failure leaves usage metadata untouched.
    fn commit_passkey_assertion_atomic(
        &self,
        assertion: PasskeyAssertionCommit<'_>,
        purpose: PasskeyAssertionPurpose<'_>,
        deployment: &str,
        enclave_key: &[u8],
        now: i64,
    ) -> Result<(), DBError>;
    fn record_user_passkey_authentication(
        &self,
        user_id: Uuid,
        passkey_id: Uuid,
        sign_count: u32,
        asserted_backup_eligible: bool,
        backup_state: bool,
    ) -> Result<(), DBError>;
    fn delete_user_passkey_by_id(&self, user_id: Uuid, passkey_id: Uuid) -> Result<(), DBError>;
    fn delete_user_passkeys_for_user(&self, user_id: Uuid) -> Result<usize, DBError>;
    fn get_app_data_migration(&self, name: &str) -> Result<Option<AppDataMigration>, DBError>;
    fn app_data_migration_exists(&self, name: &str) -> Result<bool, DBError>;
    fn create_app_data_migration(
        &self,
        new_migration: NewAppDataMigration,
    ) -> Result<AppDataMigration, DBError>;
    fn get_pool(&self) -> &diesel::r2d2::Pool<diesel::r2d2::ConnectionManager<PgConnection>>;
    fn create_enclave_secret(&self, new_secret: NewEnclaveSecret)
        -> Result<EnclaveSecret, DBError>;
    fn get_enclave_secret_by_id(&self, id: i32) -> Result<Option<EnclaveSecret>, DBError>;
    fn get_enclave_secret_by_key(&self, key: &str) -> Result<Option<EnclaveSecret>, DBError>;
    fn get_all_enclave_secrets(&self) -> Result<Vec<EnclaveSecret>, DBError>;
    fn update_enclave_secret(&self, secret: &EnclaveSecret) -> Result<(), DBError>;
    fn delete_enclave_secret(&self, secret: &EnclaveSecret) -> Result<(), DBError>;
    fn create_email_verification(
        &self,
        new_verification: NewEmailVerification,
    ) -> Result<EmailVerification, DBError>;
    fn get_email_verification_by_id(&self, id: i32) -> Result<EmailVerification, DBError>;
    fn get_email_verification_by_user_id(
        &self,
        user_id: Uuid,
    ) -> Result<EmailVerification, DBError>;
    fn get_email_verification_by_code(&self, code: Uuid) -> Result<EmailVerification, DBError>;
    fn update_email_verification(&self, verification: &EmailVerification) -> Result<(), DBError>;
    fn delete_email_verification(&self, verification: &EmailVerification) -> Result<(), DBError>;
    fn verify_email(&self, verification: &mut EmailVerification) -> Result<(), DBError>;
    fn create_password_reset_request(
        &self,
        new_request: NewPasswordResetRequest,
    ) -> Result<PasswordResetRequest, DBError>;
    fn get_password_reset_request_by_user_id_and_code(
        &self,
        user_id: Uuid,
        encrypted_code: Vec<u8>,
    ) -> Result<Option<PasswordResetRequest>, DBError>;
    fn password_reset_request_exists_for_secret(
        &self,
        user_id: Uuid,
        hashed_secret: &str,
    ) -> Result<bool, DBError>;
    #[allow(clippy::too_many_arguments)]
    fn update_user_password_and_seed_wrap(
        &self,
        user: &User,
        expected_password_enc: &[u8],
        new_password_enc: Vec<u8>,
        new_wrapping: NewUserSeedWrapping,
        deployment: &str,
        enclave_key: &[u8],
    ) -> Result<(), DBError>;
    #[allow(clippy::too_many_arguments)]
    fn change_passkey_password(
        &self,
        user: &User,
        proof: PasskeyStepUpProof<'_>,
        new_password_enc: Vec<u8>,
        new_verifier: &str,
        new_binding: &AuthBinding,
        new_session: &NewAuthSessionRow,
        deployment: &str,
    ) -> Result<(), DBError>;
    fn mark_password_reset_as_complete(
        &self,
        request: &PasswordResetRequest,
    ) -> Result<(), DBError>;
    /// Returns the number of passkeys deleted by the committed reset.
    fn complete_destructive_password_reset(
        &self,
        user: &User,
        reset_request: &PasswordResetRequest,
        new_password_enc: Vec<u8>,
        new_wrapping: NewUserSeedWrapping,
        deployment: &str,
        enclave_key: &[u8],
    ) -> Result<usize, DBError>;
    /// Consumes exactly one active, unexpired reset request for the user with
    /// the guarded row predicate (unused, unexpired, unchanged secret hash).
    /// A count other than one means the request was already consumed or
    /// changed and fails without touching anything else.
    fn consume_selected_password_reset_request(
        &self,
        user: &User,
        request: &PasswordResetRequest,
    ) -> Result<(), DBError>;
    /// Replaces the password verifier and wraps over the seed opened from
    /// `recovery_wrap`. If passkeys are enrolled, each existing wrap must
    /// open to that seed before the selected mode replaces or removes them.
    /// Consumes the active reset requests and retains the recovery wrap.
    ///
    /// The transaction locks the user row first, then rechecks the unchanged
    /// predicates (reset request, recovery wrap) before any mutation, so a
    /// concurrent completion, password change, disablement, or rotation
    /// either wins the whole commit or the call fails with
    /// `StaleCredentialState` / `PasswordResetRequestNotFound` and nothing
    /// is written.
    #[allow(clippy::too_many_arguments)]
    fn complete_preserving_password_reset(
        &self,
        user: &User,
        reset_request: &PasswordResetRequest,
        recovery_wrap: &UserSeedWrapping,
        new_password_enc: Vec<u8>,
        wrapping: RecoveryResetWrapping<'_>,
        allow_tokenless_completion: bool,
        deployment: &str,
        enclave_key: &[u8],
    ) -> Result<(), DBError>;

    // Account Deletion methods
    fn create_account_deletion_request(
        &self,
        new_request: NewAccountDeletionRequest,
    ) -> Result<AccountDeletionRequest, DBError>;
    fn get_account_deletion_request_by_user_id_and_code(
        &self,
        user_id: Uuid,
        encrypted_code: Vec<u8>,
    ) -> Result<Option<AccountDeletionRequest>, DBError>;
    fn mark_account_deletion_as_complete(
        &self,
        request: &AccountDeletionRequest,
    ) -> Result<(), DBError>;
    fn delete_user(&self, user: &User) -> Result<(), DBError>;
    fn mark_and_delete_user(
        &self,
        user: &User,
        deletion_request: &AccountDeletionRequest,
    ) -> Result<(), DBError>;

    // OAuth Provider methods
    fn create_oauth_provider(
        &self,
        new_provider: NewOAuthProvider,
    ) -> Result<OAuthProvider, DBError>;
    fn get_oauth_provider_by_id(&self, id: i32) -> Result<Option<OAuthProvider>, DBError>;
    fn get_oauth_provider_by_name(&self, name: &str) -> Result<Option<OAuthProvider>, DBError>;
    fn get_all_oauth_providers(&self) -> Result<Vec<OAuthProvider>, DBError>;
    fn update_oauth_provider(&self, provider: &OAuthProvider) -> Result<(), DBError>;
    fn delete_oauth_provider(&self, provider: &OAuthProvider) -> Result<(), DBError>;

    // User OAuth Connection methods
    fn create_user_oauth_connection(
        &self,
        new_connection: NewUserOAuthConnection,
    ) -> Result<UserOAuthConnection, DBError>;
    fn get_user_oauth_connection_by_id(
        &self,
        id: i32,
    ) -> Result<Option<UserOAuthConnection>, DBError>;
    fn get_user_oauth_connection_by_user_and_provider(
        &self,
        user_id: Uuid,
        provider_id: i32,
    ) -> Result<Option<UserOAuthConnection>, DBError>;
    fn get_project_user_oauth_connection_by_provider_subject(
        &self,
        provider_id: i32,
        provider_user_id: &str,
        project_id: i32,
    ) -> Result<Option<UserOAuthConnection>, DBError>;
    fn get_all_user_oauth_connections_for_user(
        &self,
        user_id: Uuid,
    ) -> Result<Vec<UserOAuthConnection>, DBError>;
    fn count_user_oauth_connections_for_user(&self, user_id: Uuid) -> Result<i64, DBError>;
    fn update_user_oauth_connection(&self, connection: &UserOAuthConnection)
        -> Result<(), DBError>;
    fn delete_user_oauth_connection(&self, connection: &UserOAuthConnection)
        -> Result<(), DBError>;

    fn create_token_usage(&self, new_usage: NewTokenUsage) -> Result<TokenUsage, DBError>;

    fn update_user(&self, user: &User) -> Result<(), DBError>;
    // New org-related methods
    fn create_org(&self, new_org: NewOrg) -> Result<Org, DBError>;
    fn get_org_by_id(&self, id: i32) -> Result<Org, DBError>;
    fn get_org_by_uuid(&self, uuid: Uuid) -> Result<Org, DBError>;
    fn get_org_by_name(&self, name: &str) -> Result<Option<Org>, DBError>;
    fn get_all_orgs(&self) -> Result<Vec<Org>, DBError>;
    fn update_org(&self, org: &Org) -> Result<(), DBError>;
    fn delete_org(&self, org: &Org) -> Result<(), DBError>;

    // Org project methods
    fn create_org_project(&self, new_project: NewOrgProject) -> Result<OrgProject, DBError>;
    fn get_org_project_by_id(&self, id: i32) -> Result<OrgProject, DBError>;
    fn get_org_project_by_uuid(&self, uuid: Uuid) -> Result<OrgProject, DBError>;
    fn get_org_project_by_client_id(&self, client_id: Uuid) -> Result<OrgProject, DBError>;
    fn get_org_project_by_name_and_org(
        &self,
        name: &str,
        org_id: i32,
    ) -> Result<Option<OrgProject>, DBError>;
    fn get_all_org_projects_for_org(&self, org_id: i32) -> Result<Vec<OrgProject>, DBError>;
    fn get_active_org_projects_for_org(&self, org_id: i32) -> Result<Vec<OrgProject>, DBError>;
    fn update_org_project(&self, project: &OrgProject) -> Result<(), DBError>;
    fn delete_org_project(&self, project: &OrgProject) -> Result<(), DBError>;

    // Org project secret methods
    fn create_org_project_secret(
        &self,
        new_secret: NewOrgProjectSecret,
    ) -> Result<OrgProjectSecret, DBError>;
    fn get_org_project_secret_by_id(&self, id: i32) -> Result<OrgProjectSecret, DBError>;
    fn get_org_project_secret_by_key_name_and_project(
        &self,
        key_name: &str,
        project_id: i32,
    ) -> Result<Option<OrgProjectSecret>, DBError>;
    fn project_secret_metadata(
        &self,
        project_id: i32,
        keys: Option<&[&str]>,
    ) -> Result<Vec<SecretMetadata>, DBError>;
    fn update_org_project_secret(&self, secret: &OrgProjectSecret) -> Result<(), DBError>;
    fn delete_org_project_secret(&self, secret: &OrgProjectSecret) -> Result<(), DBError>;

    // Invite code methods
    fn create_invite_code(&self, new_invite: NewInviteCode) -> Result<InviteCode, DBError>;
    fn get_invite_code_by_id(&self, id: i32) -> Result<InviteCode, DBError>;
    fn get_invite_code_by_code(&self, code: Uuid) -> Result<InviteCode, DBError>;
    fn get_invite_code_by_email_and_org(
        &self,
        email: &str,
        org_id: i32,
    ) -> Result<Option<InviteCode>, DBError>;
    fn get_all_invite_codes_for_org(&self, org_id: i32) -> Result<Vec<InviteCode>, DBError>;
    fn mark_invite_code_as_used(&self, invite: &InviteCode) -> Result<(), DBError>;
    fn update_invite_code(&self, invite: &InviteCode) -> Result<(), DBError>;
    fn delete_invite_code(&self, invite: &InviteCode) -> Result<(), DBError>;

    // Platform user methods
    fn create_platform_user(&self, new_user: NewPlatformUser) -> Result<PlatformUser, DBError>;
    fn get_platform_user_by_id(&self, id: i32) -> Result<PlatformUser, DBError>;
    fn get_platform_user_by_uuid(&self, uuid: Uuid) -> Result<PlatformUser, DBError>;
    fn is_verified_platform_owner(&self, user: Uuid, org_id: i32) -> Result<bool, DBError>;
    fn platform_organizations(&self, user: Uuid, org_id: Option<i32>) -> Result<Vec<Org>, DBError>;
    fn get_platform_user_by_email(&self, email: &str) -> Result<Option<PlatformUser>, DBError>;
    fn update_platform_user(&self, user: &PlatformUser) -> Result<(), DBError>;
    fn update_platform_user_password(
        &self,
        user: &PlatformUser,
        new_password_enc: Vec<u8>,
    ) -> Result<(), DBError>;

    // Org membership methods
    fn create_org_membership(
        &self,
        new_membership: NewOrgMembership,
    ) -> Result<OrgMembership, DBError>;
    fn get_org_membership_by_platform_user_and_org(
        &self,
        platform_user_id: Uuid,
        org_id: i32,
    ) -> Result<OrgMembership, DBError>;

    fn get_org_membership_by_platform_user_and_org_with_user(
        &self,
        platform_user_id: Uuid,
        org_id: i32,
    ) -> Result<OrgMembershipWithUser, DBError>;
    fn get_all_org_memberships_for_platform_user(
        &self,
        platform_user_id: Uuid,
    ) -> Result<Vec<OrgMembership>, DBError>;
    fn get_all_org_memberships_for_org(&self, org_id: i32) -> Result<Vec<OrgMembership>, DBError>;
    fn get_all_org_memberships_with_users_for_org(
        &self,
        org_id: i32,
    ) -> Result<Vec<OrgMembershipWithUser>, DBError>;
    fn update_org_membership(&self, membership: &OrgMembership) -> Result<(), DBError>;
    fn delete_org_membership(&self, membership: &OrgMembership) -> Result<(), DBError>;
    fn update_membership_role(
        &self,
        membership: &mut OrgMembership,
        new_role: OrgRole,
    ) -> Result<(), DBError>;
    fn delete_membership_with_owner_check(&self, membership: &OrgMembership)
        -> Result<(), DBError>;

    // project-scoped methods
    fn get_users_for_project(
        &self,
        project_id: i32,
        page: Option<i64>,
        per_page: Option<i64>,
    ) -> Result<(Vec<User>, i64), DBError>;

    fn create_org_with_owner(&self, new_org: NewOrg, owner_id: Uuid) -> Result<Org, DBError>;

    fn accept_invite_transaction(
        &self,
        invite: &InviteCode,
        new_membership: NewOrgMembership,
    ) -> Result<OrgMembership, DBError>;

    // Project settings methods
    fn get_project_settings(
        &self,
        project_id: i32,
        category: SettingCategory,
    ) -> Result<Option<ProjectSetting>, DBError>;

    fn update_project_settings(
        &self,
        project_id: i32,
        category: SettingCategory,
        settings: serde_json::Value,
    ) -> Result<ProjectSetting, DBError>;

    fn get_project_email_settings(&self, project_id: i32)
        -> Result<Option<EmailSettings>, DBError>;

    fn update_project_email_settings(
        &self,
        project_id: i32,
        settings: EmailSettings,
    ) -> Result<ProjectSetting, DBError>;

    fn update_hosted_email_settings(
        &self,
        user: Uuid,
        maple: &crate::hosted::MapleProject,
        settings: EmailSettings,
    ) -> Result<ProjectSetting, DBError>;

    fn get_project_oauth_settings(&self, project_id: i32)
        -> Result<Option<OAuthSettings>, DBError>;

    fn update_project_oauth_settings(
        &self,
        project_id: i32,
        settings: OAuthSettings,
    ) -> Result<ProjectSetting, DBError>;

    // Platform email verification methods
    fn create_platform_email_verification(
        &self,
        new_verification: NewPlatformEmailVerification,
    ) -> Result<PlatformEmailVerification, DBError>;

    fn get_platform_email_verification_by_id(
        &self,
        id: i32,
    ) -> Result<PlatformEmailVerification, DBError>;

    fn get_platform_email_verification_by_platform_user_id(
        &self,
        platform_user_id: Uuid,
    ) -> Result<PlatformEmailVerification, DBError>;

    fn get_platform_email_verification_by_code(
        &self,
        code: Uuid,
    ) -> Result<PlatformEmailVerification, DBError>;

    fn update_platform_email_verification(
        &self,
        verification: &PlatformEmailVerification,
    ) -> Result<(), DBError>;

    fn delete_platform_email_verification(
        &self,
        verification: &PlatformEmailVerification,
    ) -> Result<(), DBError>;

    fn verify_platform_email(
        &self,
        verification: &mut PlatformEmailVerification,
    ) -> Result<(), DBError>;

    // Platform password reset methods
    fn create_platform_password_reset_request(
        &self,
        new_request: NewPlatformPasswordResetRequest,
    ) -> Result<PlatformPasswordResetRequest, DBError>;

    fn get_platform_password_reset_request_by_user_id_and_code(
        &self,
        user_id: Uuid,
        encrypted_code: Vec<u8>,
    ) -> Result<Option<PlatformPasswordResetRequest>, DBError>;

    fn platform_password_reset_request_is_active_for_secret(
        &self,
        user_id: Uuid,
        hashed_secret: &str,
    ) -> Result<bool, DBError>;

    fn complete_platform_password_reset(
        &self,
        user: &PlatformUser,
        request: &PlatformPasswordResetRequest,
        password_enc: Vec<u8>,
        owner_org: Option<i32>,
    ) -> Result<bool, DBError>;

    // User API key methods
    fn create_user_api_key(&self, new_key: NewUserApiKey) -> Result<UserApiKey, DBError>;
    fn get_user_api_key_by_id(&self, id: i32) -> Result<Option<UserApiKey>, DBError>;
    fn get_user_api_key_by_hash(&self, key_hash: &str) -> Result<Option<UserApiKey>, DBError>;
    fn get_user_by_api_key_hash(&self, key_hash: &str) -> Result<Option<(User, Uuid)>, DBError>;
    fn get_all_user_api_keys_for_user(&self, user_id: Uuid) -> Result<Vec<UserApiKey>, DBError>;
    fn get_all_user_api_keys_for_user_including_revoked(
        &self,
        user_id: Uuid,
    ) -> Result<Vec<UserApiKey>, DBError>;
    fn delete_user_api_key(&self, id: i32, user_id: Uuid) -> Result<(), DBError>;
    fn delete_user_api_key_by_name(&self, name: &str, user_id: Uuid) -> Result<(), DBError>;

    // Platform invite code methods
    fn validate_platform_invite_code(&self, code: Uuid) -> Result<PlatformInviteCode, DBError>;

    // ---------- Responses API helpers ----------

    // Conversations
    fn create_conversation(
        &self,
        new_conversation: NewConversation,
    ) -> Result<Conversation, DBError>;
    fn create_conversation_project(
        &self,
        new_project: NewConversationProject,
    ) -> Result<ConversationProject, DBError>;
    fn get_conversation_by_id_and_user(
        &self,
        conversation_id: i64,
        user_id: Uuid,
    ) -> Result<Conversation, DBError>;
    fn get_conversation_by_uuid_and_user(
        &self,
        conversation_uuid: Uuid,
        user_id: Uuid,
    ) -> Result<Conversation, DBError>;
    fn get_conversation_project_by_id_and_user(
        &self,
        project_id: i64,
        user_id: Uuid,
    ) -> Result<ConversationProject, DBError>;
    fn get_conversation_project_by_uuid_and_user(
        &self,
        project_uuid: Uuid,
        user_id: Uuid,
    ) -> Result<ConversationProject, DBError>;
    fn update_conversation_metadata(
        &self,
        conversation_id: i64,
        user_id: Uuid,
        metadata_enc: Vec<u8>,
    ) -> Result<Conversation, DBError>;
    fn update_conversation(
        &self,
        conversation_id: i64,
        user_id: Uuid,
        metadata_enc: Option<Vec<u8>>,
        project_id: Option<Option<i64>>,
        is_pinned: Option<bool>,
    ) -> Result<Conversation, DBError>;
    fn batch_update_conversation_project(
        &self,
        conversation_uuids: &[Uuid],
        user_id: Uuid,
        target_project_id: Option<i64>,
    ) -> Result<(), DBError>;
    #[allow(clippy::too_many_arguments)]
    fn list_conversations(
        &self,
        user_id: Uuid,
        limit: i64,
        after: Option<Uuid>,
        order: &str,
        project_filter: ConversationProjectFilter,
        pinned: Option<bool>,
        max_bytes: usize,
    ) -> Result<BoundedPage<Conversation>, DBError>;
    fn list_conversation_projects(
        &self,
        user_id: Uuid,
        limit: i64,
        after: Option<Uuid>,
        order: &str,
        max_bytes: usize,
    ) -> Result<BoundedPage<ConversationProject>, DBError>;
    fn update_conversation_project(
        &self,
        project_id: i64,
        user_id: Uuid,
        name_enc: Option<Vec<u8>>,
        instruction_update: ProjectInstructionUpdate,
    ) -> Result<ConversationProject, DBError>;
    fn delete_conversation(&self, conversation_id: i64, user_id: Uuid) -> Result<(), DBError>;
    fn delete_all_conversations(&self, user_id: Uuid) -> Result<(), DBError>;
    fn delete_conversation_project(&self, project_id: i64, user_id: Uuid) -> Result<(), DBError>;

    // Responses (job tracker)
    fn create_response(&self, new_response: NewResponse) -> Result<Response, DBError>;
    fn create_response_with_message_and_tool_items(
        &self,
        new_response: NewResponse,
        user_message: NewUserMessage,
        tool_items: Vec<(NewToolCall, NewToolOutput)>,
    ) -> Result<PersistedResponseWithToolItems, DBError>;
    fn get_response_by_uuid_and_user(&self, uuid: Uuid, user_id: Uuid)
        -> Result<Response, DBError>;
    fn update_response_status(
        &self,
        id: i64,
        status: ResponseStatus,
        completed_at: Option<DateTime<Utc>>,
    ) -> Result<(), DBError>;
    fn update_response_status_if_current(
        &self,
        id: i64,
        current_status: ResponseStatus,
        new_status: ResponseStatus,
        completed_at: Option<DateTime<Utc>>,
    ) -> Result<bool, DBError>;
    fn cancel_response(&self, uuid: Uuid, user_id: Uuid) -> Result<Response, DBError>;
    fn delete_response(&self, uuid: Uuid, user_id: Uuid) -> Result<(), DBError>;

    #[allow(clippy::too_many_arguments)]
    fn create_conversation_with_response_and_message(
        &self,
        conversation_uuid: Uuid,
        user_id: Uuid,
        metadata_enc: Option<Vec<u8>>,
        response: Option<NewResponse>,
        first_message_content: Vec<u8>,
        first_message_tokens: i32,
        message_uuid: Uuid,
        assistant_message_uuid: Option<Uuid>,
    ) -> Result<(Conversation, Option<Response>, UserMessage), DBError>;

    // User instructions methods
    fn get_default_user_instruction(
        &self,
        user_id: Uuid,
    ) -> Result<Option<UserInstruction>, DBError>;
    fn get_project_instruction(
        &self,
        project_id: i64,
        user_id: Uuid,
    ) -> Result<Option<UserInstruction>, DBError>;
    fn get_project_instruction_for_conversation(
        &self,
        conversation_id: i64,
        user_id: Uuid,
    ) -> Result<Option<UserInstruction>, DBError>;
    fn get_user_instruction_by_uuid_and_user(
        &self,
        uuid: Uuid,
        user_id: Uuid,
    ) -> Result<UserInstruction, DBError>;
    fn create_user_instruction(
        &self,
        new_instruction: NewUserInstruction,
    ) -> Result<UserInstruction, DBError>;
    fn update_user_instruction(
        &self,
        id: i64,
        user_id: Uuid,
        name_enc: Vec<u8>,
        prompt_enc: Vec<u8>,
        prompt_tokens: i32,
        is_default: bool,
    ) -> Result<UserInstruction, DBError>;
    fn delete_user_instruction(&self, id: i64, user_id: Uuid) -> Result<(), DBError>;
    fn list_user_instructions(
        &self,
        user_id: Uuid,
        limit: i64,
        after: Option<Uuid>,
        order: &str,
        max_bytes: usize,
    ) -> Result<BoundedPage<UserInstruction>, DBError>;
    fn set_default_user_instruction(
        &self,
        id: i64,
        user_id: Uuid,
    ) -> Result<UserInstruction, DBError>;

    // User messages
    fn create_user_message(&self, new_msg: NewUserMessage) -> Result<UserMessage, DBError>;
    fn update_user_message_prompt_tokens(&self, id: i64, prompt_tokens: i32)
        -> Result<(), DBError>;
    fn get_user_message(&self, id: i64, user_id: Uuid) -> Result<UserMessage, DBError>;
    fn get_user_message_by_uuid(&self, uuid: Uuid, user_id: Uuid) -> Result<UserMessage, DBError>;
    fn user_message_uuid_exists(&self, uuid: Uuid) -> Result<bool, DBError>;

    // Assistant messages
    fn create_assistant_message(
        &self,
        new_msg: NewAssistantMessage,
    ) -> Result<AssistantMessage, DBError>;
    fn get_assistant_message_by_uuid(
        &self,
        message_uuid: Uuid,
    ) -> Result<Option<AssistantMessage>, DBError>;
    fn update_assistant_message(
        &self,
        message_uuid: Uuid,
        content_enc: Option<Vec<u8>>,
        completion_tokens: i32,
        status: String,
        finish_reason: Option<String>,
    ) -> Result<AssistantMessage, DBError>;

    // Reasoning items
    fn create_reasoning_item(&self, new_item: NewReasoningItem) -> Result<ReasoningItem, DBError>;
    fn get_reasoning_item_by_uuid(&self, item_uuid: Uuid)
        -> Result<Option<ReasoningItem>, DBError>;
    fn update_reasoning_item(
        &self,
        item_uuid: Uuid,
        content_enc: Option<Vec<u8>>,
        reasoning_tokens: i32,
        status: String,
    ) -> Result<ReasoningItem, DBError>;

    // Tool calls / outputs
    fn create_tool_call(&self, new_call: NewToolCall) -> Result<ToolCall, DBError>;
    fn get_tool_call_by_uuid(&self, uuid: Uuid, user_id: Uuid) -> Result<ToolCall, DBError>;
    fn create_tool_output(&self, new_output: NewToolOutput) -> Result<ToolOutput, DBError>;
    fn get_tool_output_by_uuid(&self, uuid: Uuid, user_id: Uuid) -> Result<ToolOutput, DBError>;

    // Complete user-scoped checkpoint snapshots; ciphertext is fetched only for selected items.
    fn load_compaction_snapshot(
        &self,
        conversation_id: i64,
        user_id: Uuid,
    ) -> Result<CompactionSnapshot, DBError>;
    fn load_compaction_items(
        &self,
        conversation_id: i64,
        user_id: Uuid,
        keys: &[ContextItemKey],
    ) -> Result<Vec<RawThreadMessage>, DBError>;
    fn list_response_compactions(
        &self,
        conversation_id: i64,
        user_id: Uuid,
        response_uuid: Uuid,
    ) -> Result<Vec<CompactionCheckpoint>, DBError>;
    fn list_conversation_compaction_markers(
        &self,
        conversation_id: i64,
        user_id: Uuid,
        limit: i64,
        after: Option<Uuid>,
        order: &str,
    ) -> Result<Vec<CompactionMarkerMetadata>, DBError>;
    fn publish_compaction_checkpoint(
        &self,
        checkpoint: NewCompactionCheckpoint,
    ) -> Result<CompactionPublishResult, DBError>;

    // Context reconstruction
    fn get_conversation_context_messages(
        &self,
        conversation_id: i64,
        limit: i64,
        after: Option<Uuid>,
        order: &str,
        max_bytes: usize,
    ) -> Result<BoundedPage<RawThreadMessage>, DBError>;
    fn get_conversation_item(
        &self,
        conversation_id: i64,
        item_uuid: Uuid,
    ) -> Result<Option<RawThreadMessage>, DBError>;
    fn get_response_context_messages(
        &self,
        response_id: i64,
    ) -> Result<Vec<RawThreadMessage>, DBError>;

    // Delete operation for user messages
    fn delete_user_message(&self, id: Uuid, user_id: Uuid) -> Result<(), DBError>;

    // Recovery wrap helpers
    fn get_recovery_wrap(&self, user_id: Uuid) -> Result<Option<UserSeedWrapping>, DBError>;
    fn insert_recovery_wrap_if_absent(
        &self,
        user: &User,
        proof: Option<PasskeyStepUpProof<'_>>,
        new_wrapping: NewUserSeedWrapping,
    ) -> Result<UserSeedWrapping, DBError>;
    fn replace_recovery_wrap_if_unchanged(
        &self,
        user: &User,
        proof: Option<PasskeyStepUpProof<'_>>,
        old_wrapping: &UserSeedWrapping,
        new_wrapping: NewUserSeedWrapping,
    ) -> Result<UserSeedWrapping, DBError>;
    fn delete_recovery_wrap_for_user(
        &self,
        user: &User,
        proof: Option<PasskeyStepUpProof<'_>>,
    ) -> Result<usize, DBError>;
    fn recovery_wrap_exists(&self, user_id: Uuid) -> Result<bool, DBError>;
}

pub(crate) struct PostgresConnection {
    db: Pool<ConnectionManager<PgConnection>>,
}

impl DBConnection for PostgresConnection {
    fn get_auth_session(&self, session_id: Uuid) -> Result<Option<AuthSessionRow>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        AuthSessionRow::get(conn, session_id)
    }

    fn list_auth_sessions_by_host_public_key(
        &self,
        host_public_key: &str,
    ) -> Result<Vec<AuthSessionRow>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        AuthSessionRow::list_by_host_public_key_global(conn, host_public_key)
    }

    fn bump_legacy_tokens_revoked_before(&self, user_id: Uuid, cutoff: i64) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        User::bump_legacy_tokens_revoked_before(conn, user_id, cutoff).map_err(DBError::from)
    }

    fn list_auth_sessions_for_user(
        &self,
        user_id: Uuid,
        category: SessionCategory,
        now: i64,
    ) -> Result<Vec<AuthSessionRow>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        AuthSessionRow::list_for_user_and_category(conn, user_id, category, now)
    }

    fn list_all_auth_sessions_for_user(
        &self,
        user_id: Uuid,
        now: i64,
    ) -> Result<Vec<AuthSessionRow>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        AuthSessionRow::list_all_for_user(conn, user_id, now)
    }

    fn insert_user_auth_session(
        &self,
        deployment: &str,
        enclave_key: &[u8],
        row: &NewAuthSessionRow,
        guard: UserSessionIssuanceGuard,
        now: i64,
    ) -> Result<AuthSessionRow, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        AuthSessionRow::insert_user_session(conn, deployment, enclave_key, row, guard, now)
    }

    fn redeem_managed_host_auth_session(
        &self,
        issuing_user_sid: Uuid,
        user_id: Uuid,
        expected_project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        new_row: &NewAuthSessionRow,
        now: i64,
    ) -> Result<AuthSessionRow, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        AuthSessionRow::redeem_managed_host_atomic(
            conn,
            issuing_user_sid,
            user_id,
            expected_project_id,
            deployment,
            enclave_key,
            new_row,
            now,
        )
    }

    fn refresh_user_auth_session(
        &self,
        session_id: Uuid,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        presented_refresh_jti: Uuid,
        new_refresh_jti: Uuid,
        refresh_ttl_secs: i64,
        now: i64,
    ) -> Result<UserRefreshOutcome, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        AuthSessionRow::refresh_user_session_atomic(
            conn,
            session_id,
            user_id,
            project_id,
            deployment,
            enclave_key,
            presented_refresh_jti,
            new_refresh_jti,
            refresh_ttl_secs,
            now,
        )
    }

    fn refresh_managed_host_auth_session(
        &self,
        session_id: Uuid,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        expected_host_public_key: &str,
        presented_refresh_jti: Uuid,
        new_refresh_jti: Uuid,
        now: i64,
    ) -> Result<ManagedHostRefreshOutcome, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        AuthSessionRow::refresh_managed_host_atomic(
            conn,
            session_id,
            user_id,
            project_id,
            deployment,
            enclave_key,
            expected_host_public_key,
            presented_refresh_jti,
            new_refresh_jti,
            now,
        )
    }

    fn revoke_auth_session(
        &self,
        session_id: Uuid,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        expected_category: SessionCategory,
        reason: RevocationReason,
        now: i64,
    ) -> Result<RevokeSessionOutcome, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        AuthSessionRow::revoke_atomic(
            conn,
            session_id,
            user_id,
            project_id,
            deployment,
            enclave_key,
            expected_category,
            reason,
            now,
        )
    }

    fn revoke_any_auth_session(
        &self,
        session_id: Uuid,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        now: i64,
    ) -> Result<RevokeAnySessionOutcome, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        AuthSessionRow::revoke_any_category_atomic(
            conn,
            session_id,
            user_id,
            project_id,
            deployment,
            enclave_key,
            now,
        )
    }

    fn revoke_other_auth_sessions(
        &self,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        preserve_session_id: Option<Uuid>,
        include_managed_hosts: bool,
        now: i64,
    ) -> Result<RevokeOtherSessionsOutcome, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        AuthSessionRow::revoke_other_sessions_atomic(
            conn,
            user_id,
            project_id,
            deployment,
            enclave_key,
            preserve_session_id,
            include_managed_hosts,
            now,
        )
    }

    fn remote_relay_candidates(
        &self,
        endpoint: &str,
    ) -> Result<Vec<crate::models::remote_enrollment::Record>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        crate::models::remote_enrollment::Record::relay_candidates(conn, endpoint)
    }
    fn put_remote_enrollment(
        &self,
        record: crate::models::remote_enrollment::Record,
        now: i64,
    ) -> Result<crate::models::remote_enrollment::Record, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        record.put(conn, now)
    }
    fn put_remote_enrollment_guarded(
        &self,
        record: crate::models::remote_enrollment::Record,
        now: i64,
        managed_host_session_id: Option<Uuid>,
        deployment: &str,
        enclave_key: &[u8],
    ) -> Result<crate::models::remote_enrollment::Record, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        record.put_guarded(conn, now, managed_host_session_id, deployment, enclave_key)
    }
    fn delete_remote_enrollment_unchanged(
        &self,
        record: &crate::models::remote_enrollment::Record,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        record.delete_unchanged(conn)
    }
    fn get_remote_enrollment(
        &self,
        user: Uuid,
        kind: &str,
        id: &str,
    ) -> Result<Option<crate::models::remote_enrollment::Record>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        crate::models::remote_enrollment::Record::get(conn, user, kind, id)
    }
    fn list_remote_enrollment(
        &self,
        user: Uuid,
        kind: &str,
    ) -> Result<Vec<crate::models::remote_enrollment::Record>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        crate::models::remote_enrollment::Record::list(conn, user, kind)
    }
    fn create_user(&self, new_user: NewUser) -> Result<User, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = new_user.insert(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to create user: {:?}", e);
        }
        result
    }

    fn get_user_by_uuid(&self, uuid: Uuid) -> Result<User, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = User::get_by_uuid(conn, uuid)?.ok_or(DBError::UserNotFound);
        if let Err(ref e) = result {
            error!("Failed to get user by UUID: {:?}", e);
        }
        result
    }

    fn get_user_by_email(&self, email: String, project_id: i32) -> Result<User, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = User::get_by_email(conn, email, project_id)?.ok_or(DBError::UserNotFound);
        if let Err(ref e) = result {
            error!("Failed to get user by email: {:?}", e);
        }
        result
    }

    fn create_user_seed_wrapping(
        &self,
        new_wrapping: NewUserSeedWrapping,
    ) -> Result<UserSeedWrapping, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        new_wrapping.insert(conn).map_err(DBError::from)
    }

    fn upsert_user_seed_wrapping(
        &self,
        new_wrapping: NewUserSeedWrapping,
    ) -> Result<UserSeedWrapping, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        new_wrapping
            .upsert_by_credential(conn)
            .map_err(DBError::from)
    }

    fn get_seed_wrap_candidates_for_user_and_kind(
        &self,
        user_id: Uuid,
        credential_kind: &str,
    ) -> Result<Vec<SeedWrapCandidate>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        get_candidates_for_user_and_kind(conn, user_id, credential_kind).map_err(DBError::from)
    }

    #[cfg(test)]
    fn get_user_seed_wrappings_for_user_and_kind(
        &self,
        user_id: Uuid,
        credential_kind: &str,
    ) -> Result<Vec<UserSeedWrapping>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserSeedWrapping::get_for_user_and_kind(conn, user_id, credential_kind)
            .map_err(DBError::from)
    }

    fn count_user_seed_wrappings_for_user_and_kind(
        &self,
        user_id: Uuid,
        credential_kind: &str,
    ) -> Result<i64, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserSeedWrapping::count_for_user_and_kind(conn, user_id, credential_kind)
            .map_err(DBError::from)
    }

    fn get_seed_wrap_references_for_user_and_kind(
        &self,
        user_id: Uuid,
        credential_kind: &str,
    ) -> Result<Vec<SeedWrapReference>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserSeedWrapping::get_references_for_user_and_kind(conn, user_id, credential_kind)
            .map_err(DBError::from)
    }

    fn get_user_seed_wrapping_by_credential(
        &self,
        user_id: Uuid,
        credential_kind: &str,
        credential_lookup_hash: &[u8],
        wrapping_version: i16,
    ) -> Result<Option<UserSeedWrapping>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserSeedWrapping::get_by_credential(
            conn,
            user_id,
            credential_kind,
            credential_lookup_hash,
            wrapping_version,
        )
        .map_err(DBError::from)
    }

    fn delete_user_seed_wrappings_for_user(&self, user_id: Uuid) -> Result<usize, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserSeedWrapping::delete_for_user(conn, user_id).map_err(DBError::from)
    }

    fn delete_user_seed_wrappings_for_user_and_kind(
        &self,
        user_id: Uuid,
        credential_kind: &str,
    ) -> Result<usize, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserSeedWrapping::delete_for_user_and_kind(conn, user_id, credential_kind)
            .map_err(DBError::from)
    }

    fn enroll_first_passkey_atomic(
        &self,
        user_id: Uuid,
        project_id: i32,
        caller_session_id: Uuid,
        expected_email: Option<&str>,
        expected_password_enc: &[u8],
        new_passkey: NewUserPasskey,
        new_wrapping: NewUserSeedWrapping,
        new_session_row: &NewAuthSessionRow,
        deployment: &str,
        enclave_key: &[u8],
        now: i64,
        budget: &FirstEnrollmentBudget,
    ) -> Result<UserPasskey, DBError> {
        let checkout_timeout = budget.phase_timeout().ok_or(DBError::DeadlineExceeded)?;
        let conn = &mut self.db.get_timeout(checkout_timeout).map_err(|err| {
            if err.to_string().contains("timed out") {
                DBError::DeadlineExceeded
            } else {
                DBError::ConnectionError
            }
        })?;
        conn.transaction::<_, DBError, _>(|conn| {
            apply_phase_timeouts_in_tx(conn, budget)?;
            let (_locked_user, verified_caller) =
                lock_user_and_verify_caller_for_passkey_change_in_tx(
                    conn,
                    user_id,
                    project_id,
                    caller_session_id,
                    expected_email,
                    expected_password_enc,
                    deployment,
                    enclave_key,
                    now,
                )?;

            apply_phase_timeouts_in_tx(conn, budget)?;
            if user_has_oauth_state_in_tx(conn, user_id)? {
                return Err(DBError::StaleCredentialState);
            }

            require_no_passkey_state_in_tx(conn, user_id)?;

            apply_phase_timeouts_in_tx(conn, budget)?;
            let deleted_password_wraps = UserSeedWrapping::delete_for_user_and_kind(
                conn,
                user_id,
                CredentialKind::Password.as_str(),
            )?;
            if deleted_password_wraps != 1 {
                return Err(DBError::StaleCredentialState);
            }

            apply_phase_timeouts_in_tx(conn, budget)?;
            let enrolled = new_passkey.insert_capped(conn)?;
            new_wrapping.insert(conn)?;

            apply_phase_timeouts_in_tx(conn, budget)?;
            AuthSessionRow::revoke_all_active_sessions_with_reason_in_tx(
                conn,
                user_id,
                project_id,
                deployment,
                enclave_key,
                RevocationReason::PasskeyEnrolled,
                now,
            )?;

            apply_phase_timeouts_in_tx(conn, budget)?;
            AuthSessionRow::insert_user_session_in_tx(
                conn,
                deployment,
                enclave_key,
                new_session_row,
                UserSessionIssuanceGuard::VerifiedCallerSession(verified_caller),
                now,
            )?;

            // Final pre-COMMIT budget check: roll back cleanly if elapsed time
            // reached the cumulative deadline before COMMIT is dispatched.
            apply_phase_timeouts_in_tx(conn, budget)?;
            Ok(enrolled)
        })
    }

    fn enroll_additional_passkey_atomic(
        &self,
        user_id: Uuid,
        project_id: i32,
        caller_session_id: Uuid,
        expected_email: Option<&str>,
        proof: PasskeyStepUpProof<'_>,
        new_passkey: NewUserPasskey,
        new_wrapping: NewUserSeedWrapping,
        deployment: &str,
        now: i64,
    ) -> Result<UserPasskey, DBError> {
        use crate::models::schema::{user_oauth_connections, user_seed_wrappings};

        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        conn.transaction::<_, DBError, _>(|conn| {
            let (locked_user, _verified_caller) =
                lock_user_and_verify_caller_for_passkey_change_in_tx(
                    conn,
                    user_id,
                    project_id,
                    caller_session_id,
                    expected_email,
                    &proof.grant.expected_password_enc,
                    deployment,
                    proof.enclave_key,
                    now,
                )?;

            if proof.grant.caller_session_id != caller_session_id {
                return Err(DBError::InvalidSessionState);
            }

            let oauth_connections: i64 = user_oauth_connections::table
                .filter(user_oauth_connections::user_id.eq(user_id))
                .count()
                .get_result(conn)?;
            let oauth_wraps: i64 = user_seed_wrappings::table
                .filter(user_seed_wrappings::user_id.eq(user_id))
                .filter(user_seed_wrappings::credential_kind.eq(CredentialKind::OAuth.as_str()))
                .count()
                .get_result(conn)?;
            if oauth_connections > 0 || oauth_wraps > 0 {
                return Err(DBError::StaleCredentialState);
            }

            verify_passkey_step_up_in_tx(conn, &locked_user, &proof)?;

            let enrolled = new_passkey.insert_capped(conn)?;
            new_wrapping.insert(conn)?;

            Ok(enrolled)
        })
    }

    fn delete_passkey_atomic(
        &self,
        user_id: Uuid,
        project_id: i32,
        caller_session_id: Uuid,
        expected_email: Option<&str>,
        expected_password_enc: &[u8],
        step_up_passkey_id: Uuid,
        step_up_lookup_hash: &[u8; 32],
        passkey_id: Uuid,
        expected_lookup_hash: &[u8],
        deployment: &str,
        enclave_key: &[u8],
        now: i64,
    ) -> Result<DeletePasskeyOutcome, DBError> {
        use crate::seed_wrapping::{passkey_credential_lookup_hash, SEED_WRAP_VERSION_V1};

        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        conn.transaction::<_, DBError, _>(|conn| {
            let (_locked_user, verified_caller) =
                lock_user_and_verify_caller_for_passkey_change_in_tx(
                    conn,
                    user_id,
                    project_id,
                    caller_session_id,
                    expected_email,
                    expected_password_enc,
                    deployment,
                    enclave_key,
                    now,
                )?;

            let passkeys = verify_passkey_bijection_in_tx(conn, user_id, project_id, enclave_key)?;
            let step_up_passkey_exists = find_matching_passkey(
                &passkeys,
                user_id,
                project_id,
                enclave_key,
                step_up_passkey_id,
                step_up_lookup_hash,
            )
            .map_err(|_| DBError::StaleCredentialState)?
            .is_some();
            if !step_up_passkey_exists {
                return Err(DBError::StaleCredentialState);
            }

            let target = passkeys
                .iter()
                .find(|pk| pk.id == passkey_id)
                .ok_or(DBError::UserPasskeyError(UserPasskeyError::NotFound))?;

            if passkeys.len() < 2 {
                return Err(DBError::StaleCredentialState);
            }

            let computed_lookup = passkey_credential_lookup_hash(
                enclave_key,
                project_id,
                user_id,
                &target.rp_id,
                &target.credential_id,
            )
            .map_err(|_| DBError::StaleCredentialState)?;
            if computed_lookup.as_bytes().as_slice() != expected_lookup_hash {
                return Err(DBError::StaleCredentialState);
            }

            UserPasskey::delete_by_id_for_user(conn, user_id, passkey_id)?;
            let deleted_wraps = UserSeedWrapping::delete_by_credential(
                conn,
                user_id,
                CredentialKind::PasswordPasskey.as_str(),
                expected_lookup_hash,
                SEED_WRAP_VERSION_V1,
            )?;
            if deleted_wraps != 1 {
                return Err(DBError::StaleCredentialState);
            }

            let revoked = AuthSessionRow::revoke_user_sessions_for_passkey_in_tx(
                conn,
                user_id,
                project_id,
                deployment,
                enclave_key,
                computed_lookup.as_bytes(),
                now,
            )?;

            Ok(DeletePasskeyOutcome {
                remaining_passkeys: passkeys.len() - 1,
                revoked_sessions: revoked.len() as u64,
                current_session_revoked: revoked.contains(&verified_caller.session_id()),
            })
        })
    }

    fn delete_last_passkey_atomic(
        &self,
        user_id: Uuid,
        project_id: i32,
        caller_session_id: Uuid,
        expected_email: Option<&str>,
        expected_password_enc: &[u8],
        step_up_passkey_id: Uuid,
        step_up_lookup_hash: &[u8; 32],
        passkey_id: Uuid,
        expected_lookup_hash: &[u8],
        new_password_wrapping: NewUserSeedWrapping,
        new_session_row: &NewAuthSessionRow,
        deployment: &str,
        enclave_key: &[u8],
        now: i64,
    ) -> Result<DeletePasskeyOutcome, DBError> {
        use crate::seed_wrapping::{passkey_credential_lookup_hash, SEED_WRAP_VERSION_V1};

        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        conn.transaction::<_, DBError, _>(|conn| {
            let (_locked_user, verified_caller) =
                lock_user_and_verify_caller_for_passkey_change_in_tx(
                    conn,
                    user_id,
                    project_id,
                    caller_session_id,
                    expected_email,
                    expected_password_enc,
                    deployment,
                    enclave_key,
                    now,
                )?;

            let passkeys = verify_passkey_bijection_in_tx(conn, user_id, project_id, enclave_key)?;
            let step_up_passkey_exists = find_matching_passkey(
                &passkeys,
                user_id,
                project_id,
                enclave_key,
                step_up_passkey_id,
                step_up_lookup_hash,
            )
            .map_err(|_| DBError::StaleCredentialState)?
            .is_some();
            if !step_up_passkey_exists {
                return Err(DBError::StaleCredentialState);
            }
            if passkeys.len() != 1 {
                return Err(DBError::StaleCredentialState);
            }
            let target = &passkeys[0];
            if target.id != passkey_id {
                return Err(DBError::UserPasskeyError(UserPasskeyError::NotFound));
            }

            let computed_lookup = passkey_credential_lookup_hash(
                enclave_key,
                project_id,
                user_id,
                &target.rp_id,
                &target.credential_id,
            )
            .map_err(|_| DBError::StaleCredentialState)?;
            if computed_lookup.as_bytes().as_slice() != expected_lookup_hash {
                return Err(DBError::StaleCredentialState);
            }

            UserPasskey::delete_by_id_for_user(conn, user_id, passkey_id)?;
            let deleted_wraps = UserSeedWrapping::delete_by_credential(
                conn,
                user_id,
                CredentialKind::PasswordPasskey.as_str(),
                expected_lookup_hash,
                SEED_WRAP_VERSION_V1,
            )?;
            if deleted_wraps != 1 {
                return Err(DBError::StaleCredentialState);
            }

            new_password_wrapping.insert(conn)?;

            // Legacy stateless tokens predate passkey attribution, so none of
            // them may outlive the switch back to password-only sign-in.
            // Managed-host sessions keep their own lifecycle.
            User::bump_legacy_tokens_revoked_before_in_tx(conn, user_id, now)?;
            let revoked = AuthSessionRow::revoke_all_user_sessions_with_reason_in_tx(
                conn,
                user_id,
                project_id,
                deployment,
                enclave_key,
                RevocationReason::PasskeyRemoved,
                now,
            )?;

            AuthSessionRow::insert_user_session_in_tx(
                conn,
                deployment,
                enclave_key,
                new_session_row,
                UserSessionIssuanceGuard::VerifiedCallerSession(verified_caller),
                now,
            )?;

            Ok(DeletePasskeyOutcome {
                remaining_passkeys: 0,
                revoked_sessions: revoked.len() as u64,
                current_session_revoked: revoked.contains(&verified_caller.session_id()),
            })
        })
    }

    fn get_user_passkeys_for_user(&self, user_id: Uuid) -> Result<Vec<UserPasskey>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserPasskey::get_for_user(conn, user_id).map_err(DBError::from)
    }

    fn get_user_passkey_by_id(
        &self,
        user_id: Uuid,
        passkey_id: Uuid,
    ) -> Result<Option<UserPasskey>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserPasskey::get_by_id_for_user(conn, user_id, passkey_id).map_err(DBError::from)
    }

    fn count_user_passkeys_for_user(&self, user_id: Uuid) -> Result<i64, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserPasskey::count_for_user(conn, user_id).map_err(DBError::from)
    }

    fn update_user_passkey_label(
        &self,
        user_id: Uuid,
        passkey_id: Uuid,
        new_label: &str,
    ) -> Result<UserPasskey, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserPasskey::update_label_for_user(conn, user_id, passkey_id, new_label)
            .map_err(DBError::from)
    }

    fn rename_passkey_atomic(
        &self,
        rename: PasskeyRenameCommit<'_>,
        deployment: &str,
        enclave_key: &[u8],
        now: i64,
    ) -> Result<UserPasskey, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        conn.transaction::<_, DBError, _>(|conn| {
            use diesel::OptionalExtension;

            let locked_user = users::table
                .filter(users::uuid.eq(rename.user_id))
                .for_update()
                .first::<User>(conn)
                .optional()?
                .ok_or(DBError::UserNotFound)?;

            if locked_user.project_id != rename.project_id {
                return Err(DBError::InvalidSessionState);
            }

            AuthSessionRow::verify_active_caller_user_session_in_tx(
                conn,
                rename.caller_session_id,
                rename.user_id,
                rename.project_id,
                deployment,
                enclave_key,
                now,
            )?;

            if locked_user.is_guest()
                || locked_user.password_enc.is_none()
                || user_has_oauth_state_in_tx(conn, rename.user_id)?
            {
                return Err(DBError::StaleCredentialState);
            }

            verify_passkey_bijection_in_tx(conn, rename.user_id, rename.project_id, enclave_key)?;

            UserPasskey::update_label_for_user(
                conn,
                rename.user_id,
                rename.passkey_id,
                rename.new_label,
            )
            .map_err(DBError::from)
        })
    }

    fn commit_passkey_assertion_atomic(
        &self,
        assertion: PasskeyAssertionCommit<'_>,
        purpose: PasskeyAssertionPurpose<'_>,
        deployment: &str,
        enclave_key: &[u8],
        now: i64,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        conn.transaction::<_, DBError, _>(|conn| {
            match purpose {
                PasskeyAssertionPurpose::Login { .. } => {
                    lock_user_for_passkey_login_in_tx(
                        conn,
                        assertion.user_id,
                        assertion.project_id,
                        assertion.expected_password_enc,
                    )?;
                }
                PasskeyAssertionPurpose::StepUp {
                    caller_session_id,
                    expected_email,
                } => {
                    lock_user_and_verify_caller_for_passkey_change_in_tx(
                        conn,
                        assertion.user_id,
                        assertion.project_id,
                        caller_session_id,
                        expected_email,
                        assertion.expected_password_enc,
                        deployment,
                        enclave_key,
                        now,
                    )?;
                }
            }

            let passkeys = UserPasskey::get_for_user(conn, assertion.user_id)?;
            find_matching_passkey(
                &passkeys,
                assertion.user_id,
                assertion.project_id,
                enclave_key,
                assertion.passkey_id,
                assertion.credential_lookup_hash,
            )
            .map_err(|_| DBError::StaleCredentialState)?
            .ok_or(DBError::StaleCredentialState)?;

            UserPasskey::record_successful_authentication(
                conn,
                assertion.user_id,
                assertion.passkey_id,
                assertion.sign_count,
                assertion.asserted_backup_eligible,
                assertion.backup_state,
            )?;

            if let PasskeyAssertionPurpose::Login { new_session } = purpose {
                AuthSessionRow::insert_user_session_in_tx(
                    conn,
                    deployment,
                    enclave_key,
                    new_session,
                    UserSessionIssuanceGuard::None,
                    now,
                )?;
            }
            Ok(())
        })
    }

    fn record_user_passkey_authentication(
        &self,
        user_id: Uuid,
        passkey_id: Uuid,
        sign_count: u32,
        asserted_backup_eligible: bool,
        backup_state: bool,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserPasskey::record_successful_authentication(
            conn,
            user_id,
            passkey_id,
            sign_count,
            asserted_backup_eligible,
            backup_state,
        )
        .map_err(DBError::from)
    }

    fn delete_user_passkey_by_id(&self, user_id: Uuid, passkey_id: Uuid) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserPasskey::delete_by_id_for_user(conn, user_id, passkey_id).map_err(DBError::from)
    }

    fn delete_user_passkeys_for_user(&self, user_id: Uuid) -> Result<usize, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserPasskey::delete_all_for_user(conn, user_id).map_err(DBError::from)
    }

    fn get_app_data_migration(&self, name: &str) -> Result<Option<AppDataMigration>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        AppDataMigration::get(conn, name).map_err(DBError::from)
    }

    fn app_data_migration_exists(&self, name: &str) -> Result<bool, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        AppDataMigration::exists(conn, name).map_err(DBError::from)
    }

    fn create_app_data_migration(
        &self,
        new_migration: NewAppDataMigration,
    ) -> Result<AppDataMigration, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        new_migration.insert(conn).map_err(DBError::from)
    }

    fn get_pool(&self) -> &diesel::r2d2::Pool<diesel::r2d2::ConnectionManager<PgConnection>> {
        &self.db
    }

    fn create_enclave_secret(
        &self,
        new_secret: NewEnclaveSecret,
    ) -> Result<EnclaveSecret, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        new_secret.insert(conn).map_err(DBError::from)
    }

    fn get_enclave_secret_by_id(&self, id: i32) -> Result<Option<EnclaveSecret>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        EnclaveSecret::get_by_id(conn, id).map_err(DBError::from)
    }

    fn get_enclave_secret_by_key(&self, key: &str) -> Result<Option<EnclaveSecret>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        EnclaveSecret::get_by_key(conn, key).map_err(DBError::from)
    }

    fn get_all_enclave_secrets(&self) -> Result<Vec<EnclaveSecret>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        EnclaveSecret::get_all(conn).map_err(DBError::from)
    }

    fn update_enclave_secret(&self, secret: &EnclaveSecret) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        secret.update(conn).map_err(DBError::from)
    }

    fn delete_enclave_secret(&self, secret: &EnclaveSecret) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        secret.delete(conn).map_err(DBError::from)
    }

    fn create_email_verification(
        &self,
        new_verification: NewEmailVerification,
    ) -> Result<EmailVerification, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        new_verification.insert(conn).map_err(DBError::from)
    }

    fn get_email_verification_by_id(&self, id: i32) -> Result<EmailVerification, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        EmailVerification::get_by_id(conn, id)?.ok_or(DBError::EmailVerificationNotFound)
    }

    fn get_email_verification_by_user_id(
        &self,
        user_id: Uuid,
    ) -> Result<EmailVerification, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        EmailVerification::get_by_user_id(conn, user_id)?.ok_or(DBError::EmailVerificationNotFound)
    }

    fn get_email_verification_by_code(&self, code: Uuid) -> Result<EmailVerification, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        EmailVerification::get_by_verification_code(conn, code)?
            .ok_or(DBError::EmailVerificationNotFound)
    }

    fn update_email_verification(&self, verification: &EmailVerification) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        verification.update(conn).map_err(DBError::from)
    }

    fn delete_email_verification(&self, verification: &EmailVerification) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        verification.delete(conn).map_err(DBError::from)
    }

    fn verify_email(&self, verification: &mut EmailVerification) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = verification.verify(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to verify email: {:?}", e);
        }
        result
    }

    fn create_password_reset_request(
        &self,
        new_request: NewPasswordResetRequest,
    ) -> Result<PasswordResetRequest, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = new_request.insert(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to create password reset request: {:?}", e);
        }
        result
    }

    fn get_password_reset_request_by_user_id_and_code(
        &self,
        user_id: Uuid,
        encrypted_code: Vec<u8>,
    ) -> Result<Option<PasswordResetRequest>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = PasswordResetRequest::get_by_user_id_and_code(conn, user_id, &encrypted_code)
            .map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to get password reset request: {:?}", e);
        }
        result
    }

    fn password_reset_request_exists_for_secret(
        &self,
        user_id: Uuid,
        hashed_secret: &str,
    ) -> Result<bool, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = PasswordResetRequest::unconsumed_exists_for_user_id_and_secret(
            conn,
            user_id,
            hashed_secret,
        )
        .map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to look up password reset request: {:?}", e);
        }
        result
    }

    fn update_user_password_and_seed_wrap(
        &self,
        user: &User,
        expected_password_enc: &[u8],
        new_password_enc: Vec<u8>,
        new_wrapping: NewUserSeedWrapping,
        deployment: &str,
        enclave_key: &[u8],
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let now = Utc::now().timestamp();
        conn.transaction::<_, DBError, _>(|conn| {
            let updated_user_count = diesel::update(
                users::table
                    .filter(users::uuid.eq(user.uuid))
                    .filter(users::password_enc.eq(Some(expected_password_enc.to_vec()))),
            )
            .set((
                users::password_enc.eq(Some(new_password_enc)),
                users::updated_at.eq(diesel::dsl::now),
            ))
            .execute(conn)?;
            if updated_user_count != 1 {
                return Err(DBError::StaleCredentialState);
            }

            require_no_passkey_state_in_tx(conn, user.uuid)?;

            UserSeedWrapping::delete_for_user_and_kind(
                conn,
                user.uuid,
                CredentialKind::Password.as_str(),
            )?;
            new_wrapping.insert(conn)?;
            AuthSessionRow::revoke_all_for_user_in_tx(
                conn,
                user.uuid,
                PasswordResetRevocationMode::PreserveAudit {
                    project_id: user.project_id,
                    deployment,
                    enclave_key,
                },
                now,
            )?;
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn change_passkey_password(
        &self,
        user: &User,
        proof: PasskeyStepUpProof<'_>,
        new_password_enc: Vec<u8>,
        new_verifier: &str,
        new_binding: &AuthBinding,
        new_session: &NewAuthSessionRow,
        deployment: &str,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let now = Utc::now().timestamp();
        conn.transaction::<_, DBError, _>(|conn| {
            // The caller is verified before the self-revocation below, and
            // that proof authorizes the replacement session.
            let (current, verified_caller) = lock_user_and_verify_caller_for_passkey_change_in_tx(
                conn,
                user.uuid,
                user.project_id,
                proof.grant.caller_session_id,
                user.email.as_deref(),
                &proof.grant.expected_password_enc,
                deployment,
                proof.enclave_key,
                now,
            )?;
            let verified = verify_passkey_step_up_in_tx(conn, &current, &proof)?;
            let passkey = &verified.grant_passkey;
            let (identifier_kind, identifier) =
                crate::AppState::password_login_identifier_for_user(&current);
            let facts = passkey.password_facts(identifier_kind, &identifier, new_verifier);
            let binding = compute_password_passkey_auth_binding(
                proof.enclave_key,
                current.project_id,
                current.uuid,
                &facts,
            )?;
            if &binding != new_binding {
                return Err(DBError::StaleCredentialState);
            }

            replace_passkey_wrappings_in_tx(
                conn,
                &current,
                &verified.all_passkeys,
                proof.enclave_key,
                new_verifier,
                proof.seed,
            )?;
            diesel::update(users::table.filter(users::uuid.eq(current.uuid)))
                .set((
                    users::password_enc.eq(Some(new_password_enc)),
                    users::updated_at.eq(diesel::dsl::now),
                ))
                .execute(conn)?;
            AuthSessionRow::revoke_all_active_sessions_with_reason_in_tx(
                conn,
                current.uuid,
                current.project_id,
                deployment,
                proof.enclave_key,
                RevocationReason::PasswordChanged,
                now,
            )?;
            AuthSessionRow::insert_user_session_in_tx(
                conn,
                deployment,
                proof.enclave_key,
                new_session,
                UserSessionIssuanceGuard::VerifiedCallerSession(verified_caller),
                now,
            )?;
            Ok(())
        })
    }

    fn mark_password_reset_as_complete(
        &self,
        request: &PasswordResetRequest,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = request.mark_as_reset(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to mark password reset request as complete: {:?}", e);
        }
        result
    }

    fn complete_destructive_password_reset(
        &self,
        user: &User,
        reset_request: &PasswordResetRequest,
        new_password_enc: Vec<u8>,
        new_wrapping: NewUserSeedWrapping,
        deployment: &str,
        enclave_key: &[u8],
    ) -> Result<usize, DBError> {
        use crate::models::schema::{
            agent_schedule_runs, agent_schedules, agents, conversation_projects,
            conversation_summaries, conversations, memory_blocks, notification_events,
            password_reset_requests, push_devices, user_api_keys, user_embeddings,
            user_instructions, user_oauth_connections, user_preferences, user_seed_wrappings,
            users,
        };

        debug!("Completing destructive password reset");
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        conn.transaction::<_, DBError, _>(|conn| {
            let user_id = user.uuid;

            let _locked_user = users::table
                .filter(users::uuid.eq(user_id))
                .for_update()
                .first::<User>(conn)?;

            let consumed_reset_count = diesel::update(
                password_reset_requests::table
                    .filter(password_reset_requests::id.eq(reset_request.id))
                    .filter(password_reset_requests::user_id.eq(user_id))
                    .filter(password_reset_requests::hashed_secret.eq(&reset_request.hashed_secret))
                    .filter(
                        password_reset_requests::encrypted_code.eq(&reset_request.encrypted_code),
                    )
                    .filter(password_reset_requests::is_reset.eq(false))
                    .filter(
                        password_reset_requests::expiration_time.gt(diesel::dsl::sql::<
                            diesel::sql_types::Timestamptz,
                        >(
                            "clock_timestamp()"
                        )),
                    ),
            )
            .set(password_reset_requests::is_reset.eq(true))
            .execute(conn)?;
            if consumed_reset_count != 1 {
                return Err(DBError::PasswordResetRequestNotFound);
            }

            diesel::update(
                password_reset_requests::table
                    .filter(password_reset_requests::user_id.eq(user_id))
                    .filter(password_reset_requests::id.ne(reset_request.id))
                    .filter(password_reset_requests::is_reset.eq(false)),
            )
            .set(password_reset_requests::is_reset.eq(true))
            .execute(conn)?;

            let removed_passkeys = UserPasskey::delete_all_for_user(conn, user_id)?;
            diesel::delete(
                user_seed_wrappings::table.filter(user_seed_wrappings::user_id.eq(user_id)),
            )
            .execute(conn)?;
            diesel::delete(
                user_oauth_connections::table.filter(user_oauth_connections::user_id.eq(user_id)),
            )
            .execute(conn)?;
            diesel::update(
                user_api_keys::table
                    .filter(user_api_keys::user_id.eq(user_id))
                    .filter(user_api_keys::revoked_at.is_null()),
            )
            .set((
                user_api_keys::revoked_at.eq(Some(Utc::now())),
                user_api_keys::key_hash.eq(None::<String>),
            ))
            .execute(conn)?;
            diesel::delete(user_embeddings::table.filter(user_embeddings::user_id.eq(user_id)))
                .execute(conn)?;
            diesel::delete(
                agent_schedule_runs::table.filter(agent_schedule_runs::user_id.eq(user_id)),
            )
            .execute(conn)?;
            diesel::delete(agent_schedules::table.filter(agent_schedules::user_id.eq(user_id)))
                .execute(conn)?;
            diesel::delete(agents::table.filter(agents::user_id.eq(user_id))).execute(conn)?;
            diesel::delete(
                notification_events::table.filter(notification_events::user_id.eq(user_id)),
            )
            .execute(conn)?;
            diesel::delete(push_devices::table.filter(push_devices::user_id.eq(user_id)))
                .execute(conn)?;
            diesel::delete(memory_blocks::table.filter(memory_blocks::user_id.eq(user_id)))
                .execute(conn)?;
            diesel::delete(user_preferences::table.filter(user_preferences::user_id.eq(user_id)))
                .execute(conn)?;
            diesel::delete(user_instructions::table.filter(user_instructions::user_id.eq(user_id)))
                .execute(conn)?;
            diesel::delete(
                conversation_projects::table.filter(conversation_projects::user_id.eq(user_id)),
            )
            .execute(conn)?;
            diesel::delete(
                conversation_summaries::table.filter(conversation_summaries::user_id.eq(user_id)),
            )
            .execute(conn)?;
            diesel::delete(conversations::table.filter(conversations::user_id.eq(user_id)))
                .execute(conn)?;

            diesel::update(users::table.filter(users::uuid.eq(user_id)))
                .set((
                    users::password_enc.eq(Some(new_password_enc)),
                    users::updated_at.eq(diesel::dsl::now),
                ))
                .execute(conn)?;

            new_wrapping.upsert_by_credential(conn)?;
            AuthSessionRow::revoke_all_for_user_in_tx(
                conn,
                user_id,
                PasswordResetRevocationMode::Destructive {
                    deployment,
                    enclave_key,
                },
                Utc::now().timestamp(),
            )?;

            Ok(removed_passkeys)
        })
    }

    fn consume_selected_password_reset_request(
        &self,
        user: &User,
        request: &PasswordResetRequest,
    ) -> Result<(), DBError> {
        use crate::models::schema::password_reset_requests;

        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let consumed_count = diesel::update(
            password_reset_requests::table
                .filter(password_reset_requests::id.eq(request.id))
                .filter(password_reset_requests::user_id.eq(user.uuid))
                .filter(password_reset_requests::hashed_secret.eq(request.hashed_secret.as_str()))
                .filter(password_reset_requests::encrypted_code.eq(&request.encrypted_code))
                .filter(password_reset_requests::is_reset.eq(false))
                .filter(
                    password_reset_requests::expiration_time.gt(diesel::dsl::sql::<
                        diesel::sql_types::Timestamptz,
                    >(
                        "clock_timestamp()"
                    )),
                ),
        )
        .set(password_reset_requests::is_reset.eq(true))
        .execute(conn)?;
        if consumed_count != 1 {
            return Err(DBError::PasswordResetRequestNotFound);
        }
        Ok(())
    }

    fn complete_preserving_password_reset(
        &self,
        user: &User,
        reset_request: &PasswordResetRequest,
        recovery_wrap: &UserSeedWrapping,
        new_password_enc: Vec<u8>,
        wrapping: RecoveryResetWrapping<'_>,
        allow_tokenless_completion: bool,
        deployment: &str,
        enclave_key: &[u8],
    ) -> Result<(), DBError> {
        use crate::models::schema::{password_reset_requests, user_seed_wrappings, users};

        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let now = Utc::now().timestamp();

        conn.transaction::<_, DBError, _>(|conn| {
            // Same user-row lock order as the destructive reset and password
            // change flows: the user row serializes every credential mutation
            // before reset requests or wraps are touched.
            let locked_user = users::table
                .filter(users::uuid.eq(user.uuid))
                .for_update()
                .first::<User>(conn)?;

            if locked_user.project_id != user.project_id || locked_user.email != user.email {
                return Err(DBError::StaleCredentialState);
            }
            if !matches!(wrapping, RecoveryResetWrapping::Password(_))
                && locked_user.password_enc != user.password_enc
            {
                return Err(DBError::StaleCredentialState);
            }

            // A client that cannot handle a tokenless outcome is refused
            // before anything is consumed, so it can retry the same proof.
            // Checked under the user lock, because a passkey enrolled after
            // the caller read the reset options turns a token-issuing reset
            // into a tokenless one.
            if !allow_tokenless_completion {
                let tokenless = match wrapping {
                    RecoveryResetWrapping::Password(_) => {
                        passkey_state_exists_in_tx(conn, user.uuid)?
                    }
                    RecoveryResetWrapping::PreservePasskeys { .. }
                    | RecoveryResetWrapping::RecoverPasskeys { .. } => true,
                };
                if tokenless {
                    return Err(DBError::TokenlessResetNotAllowed);
                }
            }

            // Recheck the unchanged reset-request predicates at commit time:
            // unused, unexpired, and still bound to the secret the proof
            // verified. The guarded count makes a concurrent completion the
            // only possible winner.
            let consumed_reset_count = diesel::update(
                password_reset_requests::table
                    .filter(password_reset_requests::id.eq(reset_request.id))
                    .filter(password_reset_requests::user_id.eq(user.uuid))
                    .filter(
                        password_reset_requests::hashed_secret
                            .eq(reset_request.hashed_secret.as_str()),
                    )
                    .filter(
                        password_reset_requests::encrypted_code.eq(&reset_request.encrypted_code),
                    )
                    .filter(password_reset_requests::is_reset.eq(false))
                    // PostgreSQL `now` is the transaction start, potentially
                    // before a long user-row lock wait. Expiry is checked here.
                    .filter(
                        password_reset_requests::expiration_time.gt(diesel::dsl::sql::<
                            diesel::sql_types::Timestamptz,
                        >(
                            "clock_timestamp()"
                        )),
                    ),
            )
            .set(password_reset_requests::is_reset.eq(true))
            .execute(conn)?;
            if consumed_reset_count != 1 {
                return Err(DBError::PasswordResetRequestNotFound);
            }

            diesel::update(
                password_reset_requests::table
                    .filter(password_reset_requests::user_id.eq(user.uuid))
                    .filter(password_reset_requests::id.ne(reset_request.id))
                    .filter(password_reset_requests::is_reset.eq(false)),
            )
            .set(password_reset_requests::is_reset.eq(true))
            .execute(conn)?;

            // The recovery wrap opened above must be the one still stored:
            // a concurrent rotation or disablement makes the opened seed
            // stale, so the whole completion fails without writing anything.
            let current_recovery = UserSeedWrapping::get_recovery_for_user(conn, user.uuid)?;
            match current_recovery {
                Some(current)
                    if current.id == recovery_wrap.id
                        && current.seed_enc == recovery_wrap.seed_enc
                        && current.credential_lookup_hash
                            == recovery_wrap.credential_lookup_hash
                        && current.wrapping_version == recovery_wrap.wrapping_version => {}
                _ => return Err(DBError::StaleCredentialState),
            }

            // Verify the stored passkey state for the requested mode before
            // any credential mutation, mirroring change_passkey_password: a
            // tampered passkey row or wrap fails the whole completion without
            // writing anything. The verifications read the locked user's
            // pre-reset password verifier from the in-memory snapshot, so the
            // password update below cannot disturb them.
            let verified_passkeys = match &wrapping {
                RecoveryResetWrapping::Password(_) => {
                    require_no_passkey_state_in_tx(conn, user.uuid)?;
                    Vec::new()
                }
                RecoveryResetWrapping::PreservePasskeys { seed, .. }
                | RecoveryResetWrapping::RecoverPasskeys { seed, .. } => {
                    verify_reset_passkey_seeds_in_tx(conn, &locked_user, enclave_key, seed)?
                }
            };

            let updated_user_count = diesel::update(users::table.filter(users::uuid.eq(user.uuid)))
                .set((
                    users::password_enc.eq(Some(new_password_enc)),
                    users::updated_at.eq(diesel::dsl::now),
                ))
                .execute(conn)?;
            if updated_user_count != 1 {
                return Err(DBError::StaleCredentialState);
            }

            let reason = match wrapping {
                RecoveryResetWrapping::Password(new_wrapping) => {
                    UserSeedWrapping::delete_for_user_and_kind(
                        conn,
                        user.uuid,
                        CredentialKind::Password.as_str(),
                    )?;
                    new_wrapping.insert(conn)?;
                    RevocationReason::PasswordChanged
                }
                RecoveryResetWrapping::PreservePasskeys { seed, new_verifier } => {
                    replace_passkey_wrappings_in_tx(
                        conn,
                        &locked_user,
                        &verified_passkeys,
                        enclave_key,
                        new_verifier,
                        seed,
                    )?;
                    RevocationReason::PasswordChanged
                }
                RecoveryResetWrapping::RecoverPasskeys { new_wrapping, .. } => {
                    UserPasskey::delete_all_for_user(conn, user.uuid)?;
                    UserSeedWrapping::delete_for_user_and_kind(
                        conn,
                        user.uuid,
                        CredentialKind::PasswordPasskey.as_str(),
                    )?;
                    new_wrapping.insert(conn)?;
                    RevocationReason::PasskeyRecovered
                }
            };

            // Use tracking for the surviving recovery credential. These columns
            // are metadata only: nothing compares them, so bumping them cannot
            // disturb a race that the checks above already resolved.
            diesel::update(
                user_seed_wrappings::table
                    .filter(user_seed_wrappings::user_id.eq(user.uuid))
                    .filter(
                        user_seed_wrappings::credential_kind.eq(CredentialKind::Recovery.as_str()),
                    ),
            )
            .set((
                user_seed_wrappings::recovery_last_used_at.eq(diesel::dsl::now),
                user_seed_wrappings::recovery_use_count
                    .eq(user_seed_wrappings::recovery_use_count + 1),
            ))
            .execute(conn)?;
            AuthSessionRow::revoke_all_active_sessions_with_reason_in_tx(
                conn,
                user.uuid,
                user.project_id,
                deployment,
                enclave_key,
                reason,
                now,
            )?;
            Ok(())
        })
    }

    // OAuth Provider method implementations
    fn create_oauth_provider(
        &self,
        new_provider: NewOAuthProvider,
    ) -> Result<OAuthProvider, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        new_provider.insert(conn).map_err(DBError::from)
    }

    fn get_oauth_provider_by_id(&self, id: i32) -> Result<Option<OAuthProvider>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        OAuthProvider::get_by_id(conn, id).map_err(DBError::from)
    }

    fn get_oauth_provider_by_name(&self, name: &str) -> Result<Option<OAuthProvider>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        OAuthProvider::get_by_name(conn, name).map_err(DBError::from)
    }

    fn get_all_oauth_providers(&self) -> Result<Vec<OAuthProvider>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        OAuthProvider::get_all(conn).map_err(DBError::from)
    }

    fn update_oauth_provider(&self, provider: &OAuthProvider) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        provider.update(conn).map_err(DBError::from)
    }

    fn delete_oauth_provider(&self, provider: &OAuthProvider) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        provider.delete(conn).map_err(DBError::from)
    }

    // User OAuth Connection method implementations
    fn create_user_oauth_connection(
        &self,
        new_connection: NewUserOAuthConnection,
    ) -> Result<UserOAuthConnection, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        new_connection.insert(conn).map_err(DBError::from)
    }

    fn get_user_oauth_connection_by_id(
        &self,
        id: i32,
    ) -> Result<Option<UserOAuthConnection>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserOAuthConnection::get_by_id(conn, id).map_err(DBError::from)
    }

    fn get_user_oauth_connection_by_user_and_provider(
        &self,
        user_id: Uuid,
        provider_id: i32,
    ) -> Result<Option<UserOAuthConnection>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserOAuthConnection::get_by_user_and_provider(conn, user_id, provider_id)
            .map_err(DBError::from)
    }

    fn get_project_user_oauth_connection_by_provider_subject(
        &self,
        provider_id: i32,
        provider_user_id: &str,
        project_id: i32,
    ) -> Result<Option<UserOAuthConnection>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserOAuthConnection::get_by_provider_subject_and_project(
            conn,
            provider_id,
            provider_user_id,
            project_id,
        )
        .map_err(DBError::from)
    }

    fn get_all_user_oauth_connections_for_user(
        &self,
        user_id: Uuid,
    ) -> Result<Vec<UserOAuthConnection>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserOAuthConnection::get_all_for_user(conn, user_id).map_err(DBError::from)
    }

    fn count_user_oauth_connections_for_user(&self, user_id: Uuid) -> Result<i64, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserOAuthConnection::count_for_user(conn, user_id).map_err(DBError::from)
    }

    fn update_user_oauth_connection(
        &self,
        connection: &UserOAuthConnection,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        connection.update(conn).map_err(DBError::from)
    }

    fn delete_user_oauth_connection(
        &self,
        connection: &UserOAuthConnection,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        connection.delete(conn).map_err(DBError::from)
    }

    fn create_token_usage(&self, new_usage: NewTokenUsage) -> Result<TokenUsage, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        new_usage.insert(conn).map_err(DBError::from)
    }

    fn update_user(&self, user: &User) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        user.update(conn).map_err(DBError::from)
    }

    // Org implementations
    fn create_org(&self, new_org: NewOrg) -> Result<Org, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = new_org.insert(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to create org: {:?}", e);
        }
        result
    }

    fn get_org_by_id(&self, id: i32) -> Result<Org, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = Org::get_by_id(conn, id)?.ok_or(DBError::OrgNotFound);
        if let Err(ref e) = result {
            error!("Failed to get org by ID: {:?}", e);
        }
        result
    }

    fn get_org_by_uuid(&self, uuid: Uuid) -> Result<Org, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = Org::get_by_uuid(conn, uuid)?.ok_or(DBError::OrgNotFound);
        if let Err(ref e) = result {
            error!("Failed to get org by UUID: {:?}", e);
        }
        result
    }

    fn get_org_by_name(&self, name: &str) -> Result<Option<Org>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = Org::get_by_name(conn, name).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to get org by name: {:?}", e);
        }
        result
    }

    fn get_all_orgs(&self) -> Result<Vec<Org>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = Org::get_all(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to get all orgs: {:?}", e);
        }
        result
    }

    fn update_org(&self, org: &Org) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = org.update(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to update org: {:?}", e);
        }
        result
    }

    fn delete_org(&self, org: &Org) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = org.delete(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to delete org: {:?}", e);
        }
        result
    }

    // Org project implementations
    fn create_org_project(&self, new_project: NewOrgProject) -> Result<OrgProject, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = new_project.insert(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to create org project: {:?}", e);
        }
        result
    }

    fn get_org_project_by_id(&self, id: i32) -> Result<OrgProject, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = OrgProject::get_by_id(conn, id)?.ok_or(DBError::OrgProjectNotFound);
        if let Err(ref e) = result {
            error!("Failed to get org project by ID: {:?}", e);
        }
        result
    }

    fn get_org_project_by_uuid(&self, uuid: Uuid) -> Result<OrgProject, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = OrgProject::get_by_uuid(conn, uuid)?.ok_or(DBError::OrgProjectNotFound);
        if let Err(ref e) = result {
            error!("Failed to get org project by UUID: {:?}", e);
        }
        result
    }

    fn get_org_project_by_client_id(&self, client_id: Uuid) -> Result<OrgProject, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result =
            OrgProject::get_by_client_id(conn, client_id)?.ok_or(DBError::OrgProjectNotFound);
        if let Err(ref e) = result {
            error!("Failed to get org project by client ID: {:?}", e);
        }
        result
    }

    fn get_org_project_by_name_and_org(
        &self,
        name: &str,
        org_id: i32,
    ) -> Result<Option<OrgProject>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = OrgProject::get_by_name_and_org(conn, name, org_id).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to get org project by name and org: {:?}", e);
        }
        result
    }

    fn get_all_org_projects_for_org(&self, org_id: i32) -> Result<Vec<OrgProject>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = OrgProject::get_all_for_org(conn, org_id).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to get all org projects for org: {:?}", e);
        }
        result
    }

    fn get_active_org_projects_for_org(&self, org_id: i32) -> Result<Vec<OrgProject>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = OrgProject::get_active_for_org(conn, org_id).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to get active org projects for org: {:?}", e);
        }
        result
    }

    fn update_org_project(&self, project: &OrgProject) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = project.update(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to update org project: {:?}", e);
        }
        result
    }

    fn delete_org_project(&self, project: &OrgProject) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = project.delete(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to delete org project: {:?}", e);
        }
        result
    }

    // Org project secret implementations
    fn create_org_project_secret(
        &self,
        new_secret: NewOrgProjectSecret,
    ) -> Result<OrgProjectSecret, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = new_secret.insert(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to create org project secret: {:?}", e);
        }
        result
    }

    fn get_org_project_secret_by_id(&self, id: i32) -> Result<OrgProjectSecret, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result =
            OrgProjectSecret::get_by_id(conn, id)?.ok_or(DBError::OrgProjectSecretNotFound);
        if let Err(ref e) = result {
            error!("Failed to get org project secret by ID: {:?}", e);
        }
        result
    }

    fn get_org_project_secret_by_key_name_and_project(
        &self,
        key_name: &str,
        project_id: i32,
    ) -> Result<Option<OrgProjectSecret>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = OrgProjectSecret::get_by_key_name_and_project(conn, key_name, project_id)
            .map_err(DBError::from);
        if let Err(ref e) = result {
            error!(
                "Failed to get org project secret by key name and project: {:?}",
                e
            );
        }
        result
    }

    fn project_secret_metadata(
        &self,
        project_id: i32,
        keys: Option<&[&str]>,
    ) -> Result<Vec<SecretMetadata>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        OrgProjectSecret::metadata_for_project(conn, project_id, keys).map_err(DBError::from)
    }

    fn update_org_project_secret(&self, secret: &OrgProjectSecret) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = secret.update(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to update org project secret: {:?}", e);
        }
        result
    }

    fn delete_org_project_secret(&self, secret: &OrgProjectSecret) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = secret.delete(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to delete org project secret: {:?}", e);
        }
        result
    }

    // Invite code implementations
    fn create_invite_code(&self, new_invite: NewInviteCode) -> Result<InviteCode, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = new_invite.insert(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to create invite code: {:?}", e);
        }
        result
    }

    fn get_invite_code_by_id(&self, id: i32) -> Result<InviteCode, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = InviteCode::get_by_id(conn, id)?.ok_or(DBError::InviteCodeNotFound);
        if let Err(ref e) = result {
            error!("Failed to get invite code by ID: {:?}", e);
        }
        result
    }

    fn get_invite_code_by_code(&self, code: Uuid) -> Result<InviteCode, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = InviteCode::get_by_code(conn, code)?.ok_or(DBError::InviteCodeNotFound);
        if let Err(ref e) = result {
            error!("Failed to get invite code by code: {:?}", e);
        }
        result
    }

    fn get_invite_code_by_email_and_org(
        &self,
        email: &str,
        org_id: i32,
    ) -> Result<Option<InviteCode>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = InviteCode::get_by_email_and_org(conn, email, org_id).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to get invite code by email and org: {:?}", e);
        }
        result
    }

    fn get_all_invite_codes_for_org(&self, org_id: i32) -> Result<Vec<InviteCode>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = InviteCode::get_all_for_org(conn, org_id).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to get all invite codes for org: {:?}", e);
        }
        result
    }

    fn mark_invite_code_as_used(&self, invite: &InviteCode) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = invite.mark_as_used(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to mark invite code as used: {:?}", e);
        }
        result
    }

    fn update_invite_code(&self, invite: &InviteCode) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = invite.update(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to update invite code: {:?}", e);
        }
        result
    }

    fn delete_invite_code(&self, invite: &InviteCode) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = invite.delete(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to delete invite code: {:?}", e);
        }
        result
    }

    // Platform user methods
    fn create_platform_user(&self, new_user: NewPlatformUser) -> Result<PlatformUser, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = new_user.insert(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to create platform user: {:?}", e);
        }
        result
    }

    fn get_platform_user_by_id(&self, id: i32) -> Result<PlatformUser, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = PlatformUser::get_by_id(conn, id)?.ok_or(DBError::PlatformUserNotFound);
        if let Err(ref e) = result {
            error!("Failed to get platform user by ID: {:?}", e);
        }
        result
    }

    fn is_verified_platform_owner(&self, user: Uuid, org_id: i32) -> Result<bool, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        PlatformUser::verified_owner(conn, user, org_id).map_err(DBError::from)
    }

    fn platform_organizations(&self, user: Uuid, org_id: Option<i32>) -> Result<Vec<Org>, DBError> {
        use crate::models::schema::{org_memberships, orgs};
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let mut query = org_memberships::table
            .inner_join(orgs::table)
            .filter(org_memberships::platform_user_id.eq(user))
            .select(orgs::all_columns)
            .into_boxed();
        if let Some(org_id) = org_id {
            query = query.filter(orgs::id.eq(org_id)).limit(1);
        }
        query.load(conn).map_err(DBError::from)
    }

    fn get_platform_user_by_uuid(&self, uuid: Uuid) -> Result<PlatformUser, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = PlatformUser::get_by_uuid(conn, uuid)?.ok_or(DBError::PlatformUserNotFound);
        if let Err(ref e) = result {
            error!("Failed to get platform user by UUID: {:?}", e);
        }
        result
    }

    fn get_platform_user_by_email(&self, email: &str) -> Result<Option<PlatformUser>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = PlatformUser::get_by_email(conn, email).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to get platform user by email: {:?}", e);
        }
        result
    }

    fn update_platform_user(&self, user: &PlatformUser) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = user.update(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to update platform user: {:?}", e);
        }
        result
    }

    fn update_platform_user_password(
        &self,
        user: &PlatformUser,
        new_password_enc: Vec<u8>,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = user
            .update_password(conn, new_password_enc)
            .map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to update platform user password: {:?}", e);
        }
        result
    }

    // Org membership methods
    fn create_org_membership(
        &self,
        new_membership: NewOrgMembership,
    ) -> Result<OrgMembership, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = new_membership
            .insert(conn)
            .map_err(DBError::OrgMembershipError);
        if let Err(ref e) = result {
            error!("Failed to create org membership: {:?}", e);
        }
        result
    }

    fn get_org_membership_by_platform_user_and_org(
        &self,
        platform_user_id: Uuid,
        org_id: i32,
    ) -> Result<OrgMembership, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = OrgMembership::get_by_platform_user_and_org(conn, platform_user_id, org_id)
            .map_err(DBError::from);
        if let Err(ref e) = result {
            error!(
                "Failed to get org membership by platform user and org: {:?}",
                e
            );
        }
        result
    }

    fn get_org_membership_by_platform_user_and_org_with_user(
        &self,
        platform_user_id: Uuid,
        org_id: i32,
    ) -> Result<OrgMembershipWithUser, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result =
            OrgMembership::get_by_platform_user_and_org_with_user(conn, platform_user_id, org_id)
                .map_err(DBError::from);
        if let Err(ref e) = result {
            error!(
                "Failed to get org membership with user info by platform user and org: {:?}",
                e
            );
        }
        result
    }

    fn get_all_org_memberships_for_platform_user(
        &self,
        platform_user_id: Uuid,
    ) -> Result<Vec<OrgMembership>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result =
            OrgMembership::get_all_for_platform_user(conn, platform_user_id).map_err(DBError::from);
        if let Err(ref e) = result {
            error!(
                "Failed to get all org memberships for platform user: {:?}",
                e
            );
        }
        result
    }

    fn get_all_org_memberships_for_org(&self, org_id: i32) -> Result<Vec<OrgMembership>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = OrgMembership::get_all_for_org(conn, org_id).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to get all org memberships for org: {:?}", e);
        }
        result
    }

    fn get_all_org_memberships_with_users_for_org(
        &self,
        org_id: i32,
    ) -> Result<Vec<OrgMembershipWithUser>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = OrgMembership::get_all_with_users_for_org(conn, org_id).map_err(DBError::from);
        if let Err(ref e) = result {
            error!(
                "Failed to get all org memberships with users for org: {:?}",
                e
            );
        }
        result
    }

    fn update_org_membership(&self, membership: &OrgMembership) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = membership.update(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to update org membership: {:?}", e);
        }
        result
    }

    fn delete_org_membership(&self, membership: &OrgMembership) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = membership.delete(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to delete org membership: {:?}", e);
        }
        result
    }

    fn update_membership_role(
        &self,
        membership: &mut OrgMembership,
        new_role: OrgRole,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = OrgMembership::update_role_with_owner_check(conn, membership, new_role)
            .map_err(|e| match e {
                OrgMembershipError::DatabaseError(diesel::result::Error::RollbackTransaction) => {
                    DBError::OrgMembershipError(OrgMembershipError::DatabaseError(
                        diesel::result::Error::RollbackTransaction,
                    ))
                }
                _ => DBError::from(e),
            });
        if let Err(ref e) = result {
            error!("Failed to update org membership role: {:?}", e);
        }
        result
    }

    fn delete_membership_with_owner_check(
        &self,
        membership: &OrgMembership,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result =
            OrgMembership::delete_with_owner_check(conn, membership).map_err(|e| match e {
                OrgMembershipError::DatabaseError(diesel::result::Error::RollbackTransaction) => {
                    DBError::OrgMembershipError(OrgMembershipError::DatabaseError(
                        diesel::result::Error::RollbackTransaction,
                    ))
                }
                _ => DBError::from(e),
            });
        if let Err(ref e) = result {
            error!("Failed to delete org membership: {:?}", e);
        }
        result
    }

    // New project-scoped methods
    fn get_users_for_project(
        &self,
        project_id: i32,
        page: Option<i64>,
        per_page: Option<i64>,
    ) -> Result<(Vec<User>, i64), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        // Get total count first
        let total = User::get_count_for_project(conn, project_id)?;

        // Default to first page with 10 items per page
        let page = page.unwrap_or(0);
        let per_page = per_page.unwrap_or(10);

        let users = User::get_all_for_project(conn, project_id, page, per_page)?;

        Ok((users, total))
    }

    fn create_org_with_owner(&self, new_org: NewOrg, owner_id: Uuid) -> Result<Org, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        conn.transaction(|conn| {
            // Create the organization
            let org = new_org.insert(conn).map_err(DBError::from)?;

            // Create ownership membership
            let new_membership = NewOrgMembership::new(owner_id, org.id, OrgRole::Owner);
            new_membership.insert(conn)?;

            Ok(org)
        })
    }

    fn accept_invite_transaction(
        &self,
        invite: &InviteCode,
        new_membership: NewOrgMembership,
    ) -> Result<OrgMembership, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        conn.transaction(|conn| {
            // Create the membership
            let membership = new_membership.insert(conn)?;

            // Mark invite as used
            invite.mark_as_used(conn)?;

            Ok(membership)
        })
    }

    // Project settings methods
    fn get_project_settings(
        &self,
        project_id: i32,
        category: SettingCategory,
    ) -> Result<Option<ProjectSetting>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        ProjectSetting::get_by_project_and_category(conn, project_id, category)
            .map_err(DBError::from)
    }

    fn update_project_settings(
        &self,
        project_id: i32,
        category: SettingCategory,
        settings: serde_json::Value,
    ) -> Result<ProjectSetting, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        // Check if settings exist
        if let Some(mut existing) =
            ProjectSetting::get_by_project_and_category(conn, project_id, category.clone())?
        {
            existing.settings = settings;
            existing.update(conn)?;
            Ok(existing)
        } else {
            // Create new settings
            let new_settings = NewProjectSetting {
                project_id,
                category: category.as_str().to_string(),
                settings,
            };
            new_settings.insert(conn).map_err(DBError::from)
        }
    }

    fn get_project_email_settings(
        &self,
        project_id: i32,
    ) -> Result<Option<EmailSettings>, DBError> {
        let settings = self.get_project_settings(project_id, SettingCategory::Email)?;

        match settings {
            Some(s) => s.get_email_settings().map(Some).map_err(DBError::from),
            None => Ok(None),
        }
    }

    fn update_project_email_settings(
        &self,
        project_id: i32,
        settings: EmailSettings,
    ) -> Result<ProjectSetting, DBError> {
        let new_settings = NewProjectSetting::new_email_settings(project_id, settings)?;
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        new_settings.upsert_email(conn).map_err(DBError::from)
    }

    fn update_hosted_email_settings(
        &self,
        user: Uuid,
        maple: &crate::hosted::MapleProject,
        settings: EmailSettings,
    ) -> Result<ProjectSetting, DBError> {
        use crate::models::schema::{org_projects, orgs};
        use diesel::OptionalExtension;
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let new_settings = NewProjectSetting::new_email_settings(maple.project_id, settings)?;
        conn.transaction(|conn| {
            // Serialize on the parent even before the first email row exists.
            let project = orgs::table
                .inner_join(org_projects::table)
                .filter(orgs::id.eq(maple.org_id))
                .filter(orgs::uuid.eq(maple.org_uuid))
                .filter(orgs::name.eq("OpenSecret"))
                .filter(org_projects::name.eq("Maple"))
                .filter(org_projects::id.eq(maple.project_id))
                .filter(org_projects::uuid.eq(maple.project_uuid))
                .filter(org_projects::client_id.eq(maple.client_id))
                .filter(org_projects::status.eq("active"))
                .select(org_projects::id)
                .for_update()
                .first::<i32>(conn)
                .optional()?;
            if project.is_none() {
                return Err(DBError::OrgProjectNotFound);
            }
            if !PlatformUser::verified_owner(conn, user, maple.org_id)? {
                return Err(DBError::OrgMembershipNotFound);
            }
            Ok(new_settings.upsert_email(conn)?)
        })
    }

    fn get_project_oauth_settings(
        &self,
        project_id: i32,
    ) -> Result<Option<OAuthSettings>, DBError> {
        let settings = self.get_project_settings(project_id, SettingCategory::OAuth)?;

        match settings {
            Some(s) => s.get_oauth_settings().map(Some).map_err(DBError::from),
            None => Ok(None),
        }
    }

    fn update_project_oauth_settings(
        &self,
        project_id: i32,
        mut settings: OAuthSettings,
    ) -> Result<ProjectSetting, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        conn.transaction::<_, DBError, _>(|conn| {
            use crate::models::schema::org_projects;

            // Lock the owning project even before its first settings row exists.
            // An older client omitting the additive lists must merge against the
            // latest committed settings, not overwrite a concurrent update.
            org_projects::table
                .filter(org_projects::id.eq(project_id))
                .select(org_projects::id)
                .for_update()
                .first::<i32>(conn)?;

            if let Some(mut existing) = ProjectSetting::get_by_project_and_category(
                conn,
                project_id,
                SettingCategory::OAuth,
            )? {
                settings.preserve_omitted_additions(&existing.get_oauth_settings()?);
                existing.settings =
                    NewProjectSetting::new_oauth_settings(project_id, settings)?.settings;
                existing.update(conn)?;
                Ok(existing)
            } else {
                NewProjectSetting::new_oauth_settings(project_id, settings)?
                    .insert(conn)
                    .map_err(DBError::from)
            }
        })
    }

    // Platform email verification implementations
    fn create_platform_email_verification(
        &self,
        new_verification: NewPlatformEmailVerification,
    ) -> Result<PlatformEmailVerification, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = new_verification.insert(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to create platform email verification: {:?}", e);
        }
        result
    }

    fn get_platform_email_verification_by_id(
        &self,
        id: i32,
    ) -> Result<PlatformEmailVerification, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = PlatformEmailVerification::get_by_id(conn, id)?
            .ok_or(DBError::PlatformEmailVerificationNotFound);
        if let Err(ref e) = result {
            error!("Failed to get platform email verification by ID: {:?}", e);
        }
        result
    }

    fn get_platform_email_verification_by_platform_user_id(
        &self,
        platform_user_id: Uuid,
    ) -> Result<PlatformEmailVerification, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = PlatformEmailVerification::get_by_platform_user_id(conn, platform_user_id)?
            .ok_or(DBError::PlatformEmailVerificationNotFound);
        if let Err(ref e) = result {
            error!(
                "Failed to get platform email verification by platform user ID: {:?}",
                e
            );
        }
        result
    }

    fn get_platform_email_verification_by_code(
        &self,
        code: Uuid,
    ) -> Result<PlatformEmailVerification, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = PlatformEmailVerification::get_by_verification_code(conn, code)?
            .ok_or(DBError::PlatformEmailVerificationNotFound);
        if let Err(ref e) = result {
            error!("Failed to get platform email verification by code: {:?}", e);
        }
        result
    }

    fn update_platform_email_verification(
        &self,
        verification: &PlatformEmailVerification,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = verification.update(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to update platform email verification: {:?}", e);
        }
        result
    }

    fn delete_platform_email_verification(
        &self,
        verification: &PlatformEmailVerification,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = verification.delete(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to delete platform email verification: {:?}", e);
        }
        result
    }

    fn verify_platform_email(
        &self,
        verification: &mut PlatformEmailVerification,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = verification.verify(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to verify platform email: {:?}", e);
        }
        result
    }

    // Platform password reset implementations
    fn create_platform_password_reset_request(
        &self,
        new_request: NewPlatformPasswordResetRequest,
    ) -> Result<PlatformPasswordResetRequest, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = new_request.insert(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to create platform password reset request: {:?}", e);
        }
        result
    }

    fn get_platform_password_reset_request_by_user_id_and_code(
        &self,
        user_id: Uuid,
        encrypted_code: Vec<u8>,
    ) -> Result<Option<PlatformPasswordResetRequest>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result =
            PlatformPasswordResetRequest::get_by_user_id_and_code(conn, user_id, &encrypted_code)
                .map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to get platform password reset request: {:?}", e);
        }
        result
    }

    fn platform_password_reset_request_is_active_for_secret(
        &self,
        user_id: Uuid,
        hashed_secret: &str,
    ) -> Result<bool, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = PlatformPasswordResetRequest::active_exists_for_user_id_and_secret(
            conn,
            user_id,
            hashed_secret,
        )
        .map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to look up platform password reset request: {:?}", e);
        }
        result
    }

    fn complete_platform_password_reset(
        &self,
        user: &PlatformUser,
        request: &PlatformPasswordResetRequest,
        password_enc: Vec<u8>,
        owner_org: Option<i32>,
    ) -> Result<bool, DBError> {
        use crate::models::schema::platform_users;
        use diesel::OptionalExtension;
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        conn.transaction(|conn| {
            // Sibling codes contend on the same account, not different code rows.
            let current = platform_users::table
                .filter(platform_users::uuid.eq(user.uuid))
                .for_update()
                .first::<PlatformUser>(conn)
                .optional()?;
            let Some(current) = current else {
                return Ok(false);
            };
            if request.platform_user_id != user.uuid
                || current.password_enc.is_none()
                || current.password_enc != user.password_enc
                || current.email != user.email
            {
                return Ok(false);
            }
            if let Some(org_id) = owner_org {
                if !PlatformUser::verified_owner(conn, user.uuid, org_id)? {
                    return Ok(false);
                }
            }
            if !request.consume_with_siblings(conn)? {
                return Ok(false);
            }
            current.update_password(conn, password_enc)?;
            Ok(true)
        })
    }

    // Platform invite code implementations
    fn validate_platform_invite_code(&self, code: Uuid) -> Result<PlatformInviteCode, DBError> {
        debug!("Validating platform invite code");
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = PlatformInviteCode::validate_code(conn, code).map_err(|e| match e {
            PlatformInviteCodeError::InviteCodeNotFound(_) => DBError::PlatformInviteCodeNotFound,
            _ => DBError::from(e),
        });
        if let Err(ref e) = result {
            error!("Failed to validate platform invite code: {:?}", e);
        }
        result
    }

    // User API key implementations
    fn create_user_api_key(&self, new_key: NewUserApiKey) -> Result<UserApiKey, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        new_key
            .insert_capped(conn, crate::models::user_api_keys::MAX_API_KEYS_PER_USER)
            .map_err(DBError::from)
    }

    fn get_user_api_key_by_id(&self, id: i32) -> Result<Option<UserApiKey>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserApiKey::get_by_id(conn, id).map_err(DBError::from)
    }

    fn get_user_api_key_by_hash(&self, key_hash: &str) -> Result<Option<UserApiKey>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserApiKey::get_by_key_hash(conn, key_hash).map_err(DBError::from)
    }

    fn get_user_by_api_key_hash(&self, key_hash: &str) -> Result<Option<(User, Uuid)>, DBError> {
        use crate::models::schema::{user_api_keys, users};
        use diesel::prelude::*;

        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        // Single JOIN query to get user and non-secret public_id directly from active API key hash
        users::table
            .inner_join(user_api_keys::table.on(users::uuid.eq(user_api_keys::user_id)))
            .filter(user_api_keys::key_hash.eq(key_hash))
            .filter(user_api_keys::revoked_at.is_null())
            .select((users::all_columns, user_api_keys::public_id))
            .first::<(User, Uuid)>(conn)
            .optional()
            .map_err(DBError::from)
    }

    fn get_all_user_api_keys_for_user(&self, user_id: Uuid) -> Result<Vec<UserApiKey>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserApiKey::get_all_for_user(conn, user_id).map_err(DBError::from)
    }

    fn get_all_user_api_keys_for_user_including_revoked(
        &self,
        user_id: Uuid,
    ) -> Result<Vec<UserApiKey>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserApiKey::get_all_for_user_including_revoked(conn, user_id).map_err(DBError::from)
    }

    fn delete_user_api_key(&self, id: i32, user_id: Uuid) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        // First verify the key belongs to the user
        // Use the same error for both "not found" and "unauthorized" to prevent information disclosure
        match UserApiKey::get_by_id(conn, id)? {
            Some(api_key) if api_key.user_id == user_id => {
                UserApiKey::delete_by_id(conn, id).map_err(DBError::from)
            }
            _ => Err(DBError::UserApiKeyError(UserApiKeyError::NotFound)),
        }
    }

    fn delete_user_api_key_by_name(&self, name: &str, user_id: Uuid) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        // First find the key by name and user_id, then delete it
        // Use the same error for both "not found" and "unauthorized" to prevent information disclosure
        UserApiKey::delete_by_name_and_user(conn, name, user_id).map_err(|e| match e {
            UserApiKeyError::NotFound => DBError::UserApiKeyError(UserApiKeyError::NotFound),
            e => DBError::from(e),
        })
    }

    // Account Deletion implementations
    fn create_account_deletion_request(
        &self,
        new_request: NewAccountDeletionRequest,
    ) -> Result<AccountDeletionRequest, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = new_request.insert(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to create account deletion request: {:?}", e);
        }
        result
    }

    fn get_account_deletion_request_by_user_id_and_code(
        &self,
        user_id: Uuid,
        encrypted_code: Vec<u8>,
    ) -> Result<Option<AccountDeletionRequest>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result =
            AccountDeletionRequest::get_by_user_id_and_code(conn, user_id, &encrypted_code)
                .map_err(DBError::from);
        if let Err(ref e) = result {
            error!("Failed to get account deletion request: {:?}", e);
        }
        result
    }

    fn mark_account_deletion_as_complete(
        &self,
        request: &AccountDeletionRequest,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        let result = request.mark_as_deleted(conn).map_err(DBError::from);
        if let Err(ref e) = result {
            error!(
                "Failed to mark account deletion request as complete: {:?}",
                e
            );
        }
        result
    }

    fn delete_user(&self, user: &User) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        // Use the User model's delete method
        user.delete(conn).map_err(DBError::from)
    }

    fn mark_and_delete_user(
        &self,
        user: &User,
        deletion_request: &AccountDeletionRequest,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        debug!("Deleting user and marking deletion request as complete");
        // Run both operations in a transaction to ensure atomicity
        conn.transaction(|tx| {
            // First mark the deletion request as complete
            deletion_request
                .mark_as_deleted(tx)
                .map_err(DBError::from)?;

            // Then delete the user
            user.delete(tx).map_err(DBError::from)?;

            Ok(())
        })
    }

    // ---------- Responses API implementations ----------

    // Conversations
    fn create_conversation(
        &self,
        new_conversation: NewConversation,
    ) -> Result<Conversation, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        new_conversation.insert(conn).map_err(DBError::from)
    }

    fn create_conversation_project(
        &self,
        new_project: NewConversationProject,
    ) -> Result<ConversationProject, DBError> {
        use crate::models::schema::users;
        use diesel::prelude::*;
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        conn.transaction::<ConversationProject, ResponsesError, _>(|tx| {
            users::table
                .filter(users::uuid.eq(new_project.user_id))
                .select(users::id)
                .for_update()
                .first::<i32>(tx)?;

            let existing_project_count =
                ConversationProject::count_for_user(tx, new_project.user_id)?;
            validate_conversation_project_limit(existing_project_count)?;

            new_project.insert(tx)
        })
        .map_err(DBError::from)
    }

    fn get_conversation_by_id_and_user(
        &self,
        conversation_id: i64,
        user_id: Uuid,
    ) -> Result<Conversation, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        Conversation::get_by_id_and_user(conn, conversation_id, user_id).map_err(DBError::from)
    }

    fn get_conversation_by_uuid_and_user(
        &self,
        conversation_uuid: Uuid,
        user_id: Uuid,
    ) -> Result<Conversation, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        Conversation::get_by_uuid_and_user(conn, conversation_uuid, user_id).map_err(DBError::from)
    }

    fn get_conversation_project_by_id_and_user(
        &self,
        project_id: i64,
        user_id: Uuid,
    ) -> Result<ConversationProject, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        ConversationProject::get_by_id_and_user(conn, project_id, user_id).map_err(DBError::from)
    }

    fn get_conversation_project_by_uuid_and_user(
        &self,
        project_uuid: Uuid,
        user_id: Uuid,
    ) -> Result<ConversationProject, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        ConversationProject::get_by_uuid_and_user(conn, project_uuid, user_id)
            .map_err(DBError::from)
    }

    fn update_conversation_metadata(
        &self,
        conversation_id: i64,
        user_id: Uuid,
        metadata_enc: Vec<u8>,
    ) -> Result<Conversation, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        Conversation::update_metadata(conn, conversation_id, user_id, metadata_enc)
            .map_err(DBError::from)
    }

    fn update_conversation(
        &self,
        conversation_id: i64,
        user_id: Uuid,
        metadata_enc: Option<Vec<u8>>,
        project_id: Option<Option<i64>>,
        is_pinned: Option<bool>,
    ) -> Result<Conversation, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        Conversation::update(
            conn,
            conversation_id,
            user_id,
            metadata_enc,
            project_id,
            is_pinned,
        )
        .map_err(DBError::from)
    }

    fn batch_update_conversation_project(
        &self,
        conversation_uuids: &[Uuid],
        user_id: Uuid,
        target_project_id: Option<i64>,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        Conversation::batch_update_project(conn, conversation_uuids, user_id, target_project_id)
            .map_err(DBError::from)
    }

    fn list_conversations(
        &self,
        user_id: Uuid,
        limit: i64,
        after: Option<Uuid>,
        order: &str,
        project_filter: ConversationProjectFilter,
        pinned: Option<bool>,
        max_bytes: usize,
    ) -> Result<BoundedPage<Conversation>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        Conversation::list_for_user(
            conn,
            user_id,
            limit,
            after,
            order,
            project_filter,
            pinned,
            max_bytes,
        )
        .map_err(DBError::from)
    }

    fn list_conversation_projects(
        &self,
        user_id: Uuid,
        limit: i64,
        after: Option<Uuid>,
        order: &str,
        max_bytes: usize,
    ) -> Result<BoundedPage<ConversationProject>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        ConversationProject::list_for_user(conn, user_id, limit, after, order, max_bytes)
            .map_err(DBError::from)
    }

    fn update_conversation_project(
        &self,
        project_id: i64,
        user_id: Uuid,
        name_enc: Option<Vec<u8>>,
        instruction_update: ProjectInstructionUpdate,
    ) -> Result<ConversationProject, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        use crate::models::schema::{conversation_projects, user_instructions};
        use diesel::prelude::*;

        conn.transaction(|tx| {
            let target = conversation_projects::table
                .filter(conversation_projects::id.eq(project_id))
                .filter(conversation_projects::user_id.eq(user_id));

            let existing_project = target
                .first::<ConversationProject>(tx)
                .optional()?
                .ok_or(diesel::result::Error::NotFound)?;

            if let Some(name_enc) = name_enc {
                diesel::update(target)
                    .set((
                        conversation_projects::name_enc.eq(name_enc),
                        conversation_projects::updated_at.eq(diesel::dsl::now),
                    ))
                    .execute(tx)?;
            }

            match instruction_update {
                ProjectInstructionUpdate::Unchanged => {}
                ProjectInstructionUpdate::Set {
                    prompt_enc,
                    prompt_tokens,
                } => {
                    let existing_instruction = user_instructions::table
                        .filter(user_instructions::user_id.eq(user_id))
                        .filter(user_instructions::project_id.eq(Some(project_id)))
                        .first::<UserInstruction>(tx)
                        .optional()?;

                    if let Some(instruction) = existing_instruction {
                        diesel::update(
                            user_instructions::table
                                .filter(user_instructions::id.eq(instruction.id)),
                        )
                        .set((
                            user_instructions::prompt_enc.eq(prompt_enc),
                            user_instructions::prompt_tokens.eq(prompt_tokens),
                            user_instructions::is_default.eq(false),
                            user_instructions::updated_at.eq(diesel::dsl::now),
                        ))
                        .execute(tx)?;
                    } else {
                        let new_instruction = NewUserInstruction {
                            uuid: Uuid::new_v4(),
                            user_id,
                            project_id: Some(project_id),
                            name_enc: None,
                            prompt_enc,
                            prompt_tokens,
                            is_default: false,
                        };

                        diesel::insert_into(user_instructions::table)
                            .values(&new_instruction)
                            .execute(tx)?;
                    }

                    diesel::update(target)
                        .set(conversation_projects::updated_at.eq(diesel::dsl::now))
                        .execute(tx)?;
                }
                ProjectInstructionUpdate::Clear => {
                    diesel::delete(
                        user_instructions::table
                            .filter(user_instructions::user_id.eq(user_id))
                            .filter(user_instructions::project_id.eq(Some(project_id))),
                    )
                    .execute(tx)?;

                    diesel::update(target)
                        .set(conversation_projects::updated_at.eq(diesel::dsl::now))
                        .execute(tx)?;
                }
            }

            conversation_projects::table
                .filter(conversation_projects::id.eq(existing_project.id))
                .filter(conversation_projects::user_id.eq(user_id))
                .first::<ConversationProject>(tx)
        })
        .map_err(|e| match e {
            diesel::result::Error::NotFound => {
                DBError::ResponsesError(ResponsesError::ConversationProjectNotFound)
            }
            _ => DBError::ResponsesError(ResponsesError::DatabaseError(e)),
        })
    }

    fn delete_conversation(&self, conversation_id: i64, user_id: Uuid) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        Conversation::delete_by_id_and_user(conn, conversation_id, user_id).map_err(DBError::from)
    }

    fn delete_all_conversations(&self, user_id: Uuid) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        Conversation::delete_all_for_user(conn, user_id).map_err(DBError::from)
    }

    fn delete_conversation_project(&self, project_id: i64, user_id: Uuid) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        ConversationProject::delete_by_id_and_user(conn, project_id, user_id).map_err(DBError::from)
    }

    // Responses (job tracker) implementations
    fn create_response(&self, new_response: NewResponse) -> Result<Response, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        new_response.insert(conn).map_err(DBError::from)
    }

    fn create_response_with_message_and_tool_items(
        &self,
        new_response: NewResponse,
        user_message: NewUserMessage,
        tool_items: Vec<(NewToolCall, NewToolOutput)>,
    ) -> Result<PersistedResponseWithToolItems, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        new_response
            .create_with_message_and_tool_items(conn, user_message, tool_items)
            .map_err(DBError::from)
    }

    fn get_response_by_uuid_and_user(
        &self,
        uuid: Uuid,
        user_id: Uuid,
    ) -> Result<Response, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        Response::get_by_uuid_and_user(conn, uuid, user_id).map_err(DBError::from)
    }

    fn update_response_status(
        &self,
        id: i64,
        status: ResponseStatus,
        completed_at: Option<DateTime<Utc>>,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        Response::update_status(conn, id, status, completed_at).map_err(DBError::from)
    }

    fn update_response_status_if_current(
        &self,
        id: i64,
        current_status: ResponseStatus,
        new_status: ResponseStatus,
        completed_at: Option<DateTime<Utc>>,
    ) -> Result<bool, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        Response::update_status_if_current(conn, id, current_status, new_status, completed_at)
            .map(|rows| rows > 0)
            .map_err(DBError::from)
    }

    fn cancel_response(&self, uuid: Uuid, user_id: Uuid) -> Result<Response, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        Response::cancel_by_uuid_and_user(conn, uuid, user_id).map_err(DBError::from)
    }

    fn delete_response(&self, uuid: Uuid, user_id: Uuid) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        CompactionCheckpoint::delete_response(conn, uuid, user_id).map_err(|error| match error {
            CompactionError::Responses(error) => DBError::ResponsesError(error),
            error => DBError::from(error),
        })
    }

    fn create_conversation_with_response_and_message(
        &self,
        conversation_uuid: Uuid,
        user_id: Uuid,
        metadata_enc: Option<Vec<u8>>,
        response: Option<NewResponse>,
        first_message_content: Vec<u8>,
        first_message_tokens: i32,
        message_uuid: Uuid,
        assistant_message_uuid: Option<Uuid>,
    ) -> Result<(Conversation, Option<Response>, UserMessage), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        NewConversation::create_with_response_and_message(
            conn,
            conversation_uuid,
            user_id,
            metadata_enc,
            response,
            first_message_content,
            first_message_tokens,
            message_uuid,
            assistant_message_uuid,
        )
        .map_err(DBError::from)
    }

    // User instructions implementations
    fn get_default_user_instruction(
        &self,
        user_id: Uuid,
    ) -> Result<Option<UserInstruction>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        use crate::models::schema::user_instructions;
        use diesel::prelude::*;

        user_instructions::table
            .filter(user_instructions::user_id.eq(user_id))
            .filter(user_instructions::project_id.is_null())
            .filter(user_instructions::is_default.eq(true))
            .first::<UserInstruction>(conn)
            .optional()
            .map_err(|e| DBError::ResponsesError(ResponsesError::DatabaseError(e)))
    }

    fn get_project_instruction(
        &self,
        project_id: i64,
        user_id: Uuid,
    ) -> Result<Option<UserInstruction>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        use crate::models::schema::user_instructions;
        use diesel::prelude::*;

        user_instructions::table
            .filter(user_instructions::user_id.eq(user_id))
            .filter(user_instructions::project_id.eq(Some(project_id)))
            .first::<UserInstruction>(conn)
            .optional()
            .map_err(|e| DBError::ResponsesError(ResponsesError::DatabaseError(e)))
    }

    fn get_project_instruction_for_conversation(
        &self,
        conversation_id: i64,
        user_id: Uuid,
    ) -> Result<Option<UserInstruction>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        use crate::models::schema::{conversations, user_instructions};
        use diesel::prelude::*;

        let project_id = conversations::table
            .filter(conversations::id.eq(conversation_id))
            .filter(conversations::user_id.eq(user_id))
            .select(conversations::project_id)
            .first::<Option<i64>>(conn)
            .optional()
            .map_err(|e| DBError::ResponsesError(ResponsesError::DatabaseError(e)))?
            .ok_or(DBError::ResponsesError(
                ResponsesError::ConversationNotFound,
            ))?;

        match project_id {
            Some(project_id) => user_instructions::table
                .filter(user_instructions::user_id.eq(user_id))
                .filter(user_instructions::project_id.eq(Some(project_id)))
                .first::<UserInstruction>(conn)
                .optional()
                .map_err(|e| DBError::ResponsesError(ResponsesError::DatabaseError(e))),
            None => Ok(None),
        }
    }

    fn get_user_instruction_by_uuid_and_user(
        &self,
        uuid: Uuid,
        user_id: Uuid,
    ) -> Result<UserInstruction, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        use crate::models::schema::user_instructions;
        use diesel::prelude::*;

        user_instructions::table
            .filter(user_instructions::uuid.eq(uuid))
            .filter(user_instructions::user_id.eq(user_id))
            .filter(user_instructions::project_id.is_null())
            .first::<UserInstruction>(conn)
            .map_err(|e| match e {
                diesel::result::Error::NotFound => {
                    DBError::ResponsesError(ResponsesError::SystemPromptNotFound)
                }
                _ => DBError::ResponsesError(ResponsesError::DatabaseError(e)),
            })
    }

    fn create_user_instruction(
        &self,
        new_instruction: NewUserInstruction,
    ) -> Result<UserInstruction, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        use crate::models::schema::{user_instructions, users};
        use diesel::prelude::*;

        conn.transaction::<UserInstruction, ResponsesError, _>(|tx| {
            users::table
                .filter(users::uuid.eq(new_instruction.user_id))
                .select(users::id)
                .for_update()
                .first::<i32>(tx)?;

            if new_instruction.project_id.is_none() {
                let existing_count =
                    UserInstruction::count_personal_for_user(tx, new_instruction.user_id)?;
                validate_user_instruction_limit(existing_count)?;
            }

            // If this instruction should be default, clear other defaults first
            if new_instruction.is_default {
                diesel::update(
                    user_instructions::table
                        .filter(user_instructions::user_id.eq(new_instruction.user_id))
                        .filter(user_instructions::project_id.is_null())
                        .filter(user_instructions::is_default.eq(true)),
                )
                .set(user_instructions::is_default.eq(false))
                .execute(tx)?;
            }

            diesel::insert_into(user_instructions::table)
                .values(&new_instruction)
                .get_result(tx)
                .map_err(ResponsesError::DatabaseError)
        })
        .map_err(DBError::from)
    }

    fn update_user_instruction(
        &self,
        id: i64,
        user_id: Uuid,
        name_enc: Vec<u8>,
        prompt_enc: Vec<u8>,
        prompt_tokens: i32,
        is_default: bool,
    ) -> Result<UserInstruction, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        use crate::models::schema::user_instructions;
        use diesel::prelude::*;

        conn.transaction(|tx| {
            // If setting this as default, clear other defaults first
            if is_default {
                diesel::update(
                    user_instructions::table
                        .filter(user_instructions::user_id.eq(user_id))
                        .filter(user_instructions::project_id.is_null())
                        .filter(user_instructions::is_default.eq(true))
                        .filter(user_instructions::id.ne(id)),
                )
                .set(user_instructions::is_default.eq(false))
                .execute(tx)?;
            }

            diesel::update(
                user_instructions::table
                    .filter(user_instructions::id.eq(id))
                    .filter(user_instructions::user_id.eq(user_id))
                    .filter(user_instructions::project_id.is_null()),
            )
            .set((
                user_instructions::name_enc.eq(Some(name_enc)),
                user_instructions::prompt_enc.eq(prompt_enc),
                user_instructions::prompt_tokens.eq(prompt_tokens),
                user_instructions::is_default.eq(is_default),
                user_instructions::updated_at.eq(diesel::dsl::now),
            ))
            .get_result(tx)
        })
        .map_err(|e| DBError::ResponsesError(ResponsesError::DatabaseError(e)))
    }

    fn delete_user_instruction(&self, id: i64, user_id: Uuid) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        use crate::models::schema::user_instructions;
        use diesel::prelude::*;

        diesel::delete(
            user_instructions::table
                .filter(user_instructions::id.eq(id))
                .filter(user_instructions::user_id.eq(user_id))
                .filter(user_instructions::project_id.is_null()),
        )
        .execute(conn)
        .map(|rows| {
            if rows == 0 {
                Err(DBError::ResponsesError(
                    ResponsesError::SystemPromptNotFound,
                ))
            } else {
                Ok(())
            }
        })?
    }

    fn list_user_instructions(
        &self,
        user_id: Uuid,
        limit: i64,
        after: Option<Uuid>,
        order: &str,
        max_bytes: usize,
    ) -> Result<BoundedPage<UserInstruction>, DBError> {
        if limit <= 0 {
            return Ok(BoundedPage {
                items: Vec::new(),
                has_more: false,
            });
        }

        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        use crate::models::schema::user_instructions;
        use diesel::dsl::sql;
        use diesel::prelude::*;
        use diesel::sql_types::BigInt;

        let mut query = user_instructions::table
            .filter(user_instructions::user_id.eq(user_id))
            .filter(user_instructions::project_id.is_null())
            .into_boxed();

        if let Some(after_uuid) = after {
            let cursor_instruction = user_instructions::table
                .filter(user_instructions::uuid.eq(after_uuid))
                .filter(user_instructions::user_id.eq(user_id))
                .filter(user_instructions::project_id.is_null())
                .select((user_instructions::updated_at, user_instructions::id))
                .first::<(DateTime<Utc>, i64)>(conn)
                .optional()?;

            if let Some((updated_at, id)) = cursor_instruction {
                if order == "desc" {
                    query = query.filter(
                        user_instructions::updated_at.lt(updated_at).or(
                            user_instructions::updated_at
                                .eq(updated_at)
                                .and(user_instructions::id.lt(id)),
                        ),
                    );
                } else {
                    query = query.filter(
                        user_instructions::updated_at.gt(updated_at).or(
                            user_instructions::updated_at
                                .eq(updated_at)
                                .and(user_instructions::id.gt(id)),
                        ),
                    );
                }
            }
        }

        if order == "desc" {
            query = query.order((
                user_instructions::updated_at.desc(),
                user_instructions::id.desc(),
            ));
        } else {
            query = query.order((
                user_instructions::updated_at.asc(),
                user_instructions::id.asc(),
            ));
        }

        let candidates: Vec<(i64, usize)> = query
            .select((
                user_instructions::id,
                sql::<BigInt>(
                    "(COALESCE(octet_length(name_enc), 0)::bigint + COALESCE(octet_length(prompt_enc), 0)::bigint)",
                ),
            ))
            .limit(limit.saturating_add(1))
            .load::<(i64, i64)>(conn)
            .map_err(|e| DBError::ResponsesError(ResponsesError::DatabaseError(e)))?
            .into_iter()
            .map(|(id, len)| (id, usize::try_from(len.max(0)).unwrap_or(usize::MAX)))
            .collect();

        let (admitted_ids, has_more) =
            select_bounded_page_ids(&candidates, limit as usize, max_bytes);
        if admitted_ids.is_empty() {
            return Ok(BoundedPage {
                items: Vec::new(),
                has_more: false,
            });
        }

        let rows = user_instructions::table
            .filter(user_instructions::user_id.eq(user_id))
            .filter(user_instructions::project_id.is_null())
            .filter(user_instructions::id.eq_any(&admitted_ids))
            .load::<UserInstruction>(conn)
            .map_err(|e| DBError::ResponsesError(ResponsesError::DatabaseError(e)))?;
        let mut by_id: std::collections::HashMap<i64, UserInstruction> =
            rows.into_iter().map(|row| (row.id, row)).collect();
        let items = admitted_ids
            .into_iter()
            .filter_map(|id| by_id.remove(&id))
            .collect();

        Ok(BoundedPage { items, has_more })
    }

    fn set_default_user_instruction(
        &self,
        id: i64,
        user_id: Uuid,
    ) -> Result<UserInstruction, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;

        use crate::models::schema::user_instructions;
        use diesel::prelude::*;

        conn.transaction(|tx| {
            // Clear all defaults for this user
            diesel::update(
                user_instructions::table
                    .filter(user_instructions::user_id.eq(user_id))
                    .filter(user_instructions::project_id.is_null())
                    .filter(user_instructions::is_default.eq(true)),
            )
            .set(user_instructions::is_default.eq(false))
            .execute(tx)?;

            // Set this one as default
            diesel::update(
                user_instructions::table
                    .filter(user_instructions::id.eq(id))
                    .filter(user_instructions::user_id.eq(user_id))
                    .filter(user_instructions::project_id.is_null()),
            )
            .set((
                user_instructions::is_default.eq(true),
                user_instructions::updated_at.eq(diesel::dsl::now),
            ))
            .get_result(tx)
        })
        .map_err(|e| DBError::ResponsesError(ResponsesError::DatabaseError(e)))
    }

    // User messages
    fn create_user_message(&self, new_msg: NewUserMessage) -> Result<UserMessage, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        new_msg.insert(conn).map_err(DBError::from)
    }

    fn update_user_message_prompt_tokens(
        &self,
        id: i64,
        prompt_tokens: i32,
    ) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        use crate::models::schema::user_messages;
        use diesel::prelude::*;

        diesel::update(user_messages::table.filter(user_messages::id.eq(id)))
            .set(user_messages::prompt_tokens.eq(prompt_tokens))
            .execute(conn)
            .map(|_| ())
            .map_err(|e| DBError::ResponsesError(ResponsesError::DatabaseError(e)))
    }

    fn get_user_message(&self, id: i64, user_id: Uuid) -> Result<UserMessage, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserMessage::get_by_id_and_user(conn, id, user_id).map_err(DBError::from)
    }

    fn get_user_message_by_uuid(&self, uuid: Uuid, user_id: Uuid) -> Result<UserMessage, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserMessage::get_by_uuid_and_user(conn, uuid, user_id).map_err(DBError::from)
    }

    fn user_message_uuid_exists(&self, uuid: Uuid) -> Result<bool, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserMessage::uuid_exists(conn, uuid).map_err(DBError::from)
    }

    // Assistant messages
    fn create_assistant_message(
        &self,
        new_msg: NewAssistantMessage,
    ) -> Result<AssistantMessage, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        new_msg.insert(conn).map_err(DBError::from)
    }

    fn get_assistant_message_by_uuid(
        &self,
        message_uuid: Uuid,
    ) -> Result<Option<AssistantMessage>, DBError> {
        use crate::models::schema::assistant_messages::dsl::*;
        use diesel::{ExpressionMethods, OptionalExtension, QueryDsl, RunQueryDsl};
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        assistant_messages
            .filter(uuid.eq(message_uuid))
            .first::<AssistantMessage>(conn)
            .optional()
            .map_err(DBError::from)
    }

    fn update_assistant_message(
        &self,
        message_uuid: Uuid,
        content_enc: Option<Vec<u8>>,
        completion_tokens: i32,
        status: String,
        finish_reason: Option<String>,
    ) -> Result<AssistantMessage, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        AssistantMessage::update(
            conn,
            message_uuid,
            content_enc,
            completion_tokens,
            status,
            finish_reason,
        )
        .map_err(DBError::from)
    }

    // Reasoning items
    fn create_reasoning_item(&self, new_item: NewReasoningItem) -> Result<ReasoningItem, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        new_item.insert(conn).map_err(DBError::from)
    }

    fn get_reasoning_item_by_uuid(
        &self,
        item_uuid: Uuid,
    ) -> Result<Option<ReasoningItem>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        ReasoningItem::get_by_uuid(conn, item_uuid).map_err(DBError::from)
    }

    fn update_reasoning_item(
        &self,
        item_uuid: Uuid,
        content_enc: Option<Vec<u8>>,
        reasoning_tokens: i32,
        status: String,
    ) -> Result<ReasoningItem, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        ReasoningItem::update(conn, item_uuid, content_enc, reasoning_tokens, status)
            .map_err(DBError::from)
    }

    // Tool calls / outputs
    fn create_tool_call(&self, new_call: NewToolCall) -> Result<ToolCall, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        new_call.insert(conn).map_err(DBError::from)
    }

    fn get_tool_call_by_uuid(&self, uuid: Uuid, user_id: Uuid) -> Result<ToolCall, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        ToolCall::get_by_uuid(conn, uuid, user_id).map_err(DBError::from)
    }

    fn create_tool_output(&self, new_output: NewToolOutput) -> Result<ToolOutput, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        new_output.insert(conn).map_err(DBError::from)
    }

    fn get_tool_output_by_uuid(&self, uuid: Uuid, user_id: Uuid) -> Result<ToolOutput, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        ToolOutput::get_by_uuid(conn, uuid, user_id).map_err(DBError::from)
    }

    // Context reconstruction
    fn get_conversation_context_messages(
        &self,
        conversation_id: i64,
        limit: i64,
        after: Option<Uuid>,
        order: &str,
        max_bytes: usize,
    ) -> Result<BoundedPage<RawThreadMessage>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        RawThreadMessage::get_conversation_context(
            conn,
            conversation_id,
            limit,
            after,
            order,
            max_bytes,
        )
        .map_err(DBError::from)
    }

    fn get_conversation_item(
        &self,
        conversation_id: i64,
        item_uuid: Uuid,
    ) -> Result<Option<RawThreadMessage>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        RawThreadMessage::get_conversation_item(conn, conversation_id, item_uuid)
            .map_err(DBError::from)
    }

    fn get_response_context_messages(
        &self,
        response_id: i64,
    ) -> Result<Vec<RawThreadMessage>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        RawThreadMessage::get_response_context(conn, response_id).map_err(DBError::from)
    }

    fn load_compaction_snapshot(
        &self,
        conversation_id: i64,
        user_id: Uuid,
    ) -> Result<CompactionSnapshot, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        CompactionSnapshot::load(conn, conversation_id, user_id).map_err(DBError::from)
    }

    fn load_compaction_items(
        &self,
        conversation_id: i64,
        user_id: Uuid,
        keys: &[ContextItemKey],
    ) -> Result<Vec<RawThreadMessage>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        CompactionSnapshot::load_items(conn, conversation_id, user_id, keys).map_err(DBError::from)
    }

    fn list_response_compactions(
        &self,
        conversation_id: i64,
        user_id: Uuid,
        response_uuid: Uuid,
    ) -> Result<Vec<CompactionCheckpoint>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        CompactionCheckpoint::list_for_response(conn, conversation_id, user_id, response_uuid)
            .map_err(DBError::from)
    }

    fn publish_compaction_checkpoint(
        &self,
        checkpoint: NewCompactionCheckpoint,
    ) -> Result<CompactionPublishResult, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        CompactionCheckpoint::publish(conn, checkpoint).map_err(DBError::from)
    }

    fn list_conversation_compaction_markers(
        &self,
        conversation_id: i64,
        user_id: Uuid,
        limit: i64,
        after: Option<Uuid>,
        order: &str,
    ) -> Result<Vec<CompactionMarkerMetadata>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        CompactionCheckpoint::list_markers(conn, conversation_id, user_id, limit, after, order)
            .map_err(DBError::from)
    }

    fn delete_user_message(&self, id: Uuid, user_id: Uuid) -> Result<(), DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        CompactionCheckpoint::delete_user_message(conn, id, user_id).map_err(|error| match error {
            CompactionError::Responses(error) => DBError::ResponsesError(error),
            error => DBError::from(error),
        })
    }

    // Recovery wrap helpers
    fn get_recovery_wrap(&self, user_id: Uuid) -> Result<Option<UserSeedWrapping>, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        UserSeedWrapping::get_recovery_for_user(conn, user_id).map_err(DBError::from)
    }

    fn insert_recovery_wrap_if_absent(
        &self,
        user: &User,
        proof: Option<PasskeyStepUpProof<'_>>,
        new_wrapping: NewUserSeedWrapping,
    ) -> Result<UserSeedWrapping, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        conn.transaction::<_, DBError, _>(|conn| {
            lock_recovery_management_user(conn, user, proof.as_ref())?;
            if new_wrapping.user_id != user.uuid {
                return Err(DBError::StaleCredentialState);
            }
            let existing = UserSeedWrapping::get_recovery_for_user(conn, new_wrapping.user_id)?;
            if existing.is_some() {
                return Err(DBError::StaleCredentialState);
            }
            new_wrapping.insert(conn).map_err(|e| match e {
                UserSeedWrappingError::DatabaseError(diesel::result::Error::DatabaseError(
                    diesel::result::DatabaseErrorKind::UniqueViolation,
                    _,
                )) => DBError::StaleCredentialState,
                other => DBError::from(other),
            })
        })
    }

    fn replace_recovery_wrap_if_unchanged(
        &self,
        user: &User,
        proof: Option<PasskeyStepUpProof<'_>>,
        old_wrapping: &UserSeedWrapping,
        new_wrapping: NewUserSeedWrapping,
    ) -> Result<UserSeedWrapping, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        conn.transaction::<_, DBError, _>(|conn| {
            lock_recovery_management_user(conn, user, proof.as_ref())?;
            if old_wrapping.user_id != user.uuid || new_wrapping.user_id != user.uuid {
                return Err(DBError::StaleCredentialState);
            }
            let current = UserSeedWrapping::get_recovery_for_user(conn, old_wrapping.user_id)?;
            match current {
                Some(existing)
                    if existing.id == old_wrapping.id
                        && existing.seed_enc == old_wrapping.seed_enc
                        && existing.credential_lookup_hash
                            == old_wrapping.credential_lookup_hash
                        && existing.wrapping_version == old_wrapping.wrapping_version =>
                {
                    // The `id` check above is a soft guard; the conditional DELETE below is the
                    // actual CAS -- it only removes the exact row we think we’re replacing. If
                    // another transaction already replaced or deleted it, the count will be 0
                    // and we return StaleCredentialState instead of clobbering a newer wrap.
                    use crate::models::schema::user_seed_wrappings;
                    let deleted = diesel::delete(
                        user_seed_wrappings::table
                            .filter(user_seed_wrappings::user_id.eq(old_wrapping.user_id))
                            .filter(user_seed_wrappings::id.eq(old_wrapping.id))
                            .filter(user_seed_wrappings::seed_enc.eq(&old_wrapping.seed_enc))
                            .filter(
                                user_seed_wrappings::credential_lookup_hash
                                    .eq(&old_wrapping.credential_lookup_hash),
                            )
                            .filter(
                                user_seed_wrappings::wrapping_version
                                    .eq(old_wrapping.wrapping_version),
                            )
                            .filter(
                                user_seed_wrappings::credential_kind
                                    .eq(CredentialKind::Recovery.as_str()),
                            ),
                    )
                    .execute(conn)
                    .map_err(DBError::from)?;
                    if deleted != 1 {
                        return Err(DBError::StaleCredentialState);
                    }
                    new_wrapping.insert(conn).map_err(DBError::from)
                }
                _ => Err(DBError::StaleCredentialState),
            }
        })
    }

    fn delete_recovery_wrap_for_user(
        &self,
        user: &User,
        proof: Option<PasskeyStepUpProof<'_>>,
    ) -> Result<usize, DBError> {
        let conn = &mut self.db.get().map_err(|_| DBError::ConnectionError)?;
        conn.transaction::<_, DBError, _>(|conn| {
            lock_recovery_management_user(conn, user, proof.as_ref())?;
            UserSeedWrapping::delete_for_user_and_kind(
                conn,
                user.uuid,
                CredentialKind::Recovery.as_str(),
            )
            .map_err(DBError::from)
        })
    }

    fn recovery_wrap_exists(&self, user_id: Uuid) -> Result<bool, DBError> {
        self.get_recovery_wrap(user_id).map(|wrap| wrap.is_some())
    }

    // Maintenance
}

/// Credential writes serialize on the user before touching wraps. For a
/// passkey account, the step-up caller's session must still be active before
/// anything else is checked. Then recheck the password snapshot verified by
/// step-up, so an in-flight management request cannot install an old seed or
/// disable recovery after a reset, password change, or sign-out.
fn lock_recovery_management_user(
    conn: &mut PgConnection,
    expected: &User,
    proof: Option<&PasskeyStepUpProof<'_>>,
) -> Result<(), DBError> {
    // Password-only accounts keep accepting the caller they always have: they
    // have no passkey to bind a grant to, and requiring a durable session here
    // would change legacy-token behavior outside passkey management.
    let Some(proof) = proof else {
        let current = users::table
            .filter(users::uuid.eq(expected.uuid))
            .for_update()
            .first::<User>(conn)?;
        if current.password_enc != expected.password_enc
            || current.project_id != expected.project_id
            || current.email != expected.email
        {
            return Err(DBError::StaleCredentialState);
        }
        return require_no_passkey_state_in_tx(conn, current.uuid);
    };

    let expected_password_enc = expected
        .password_enc
        .as_deref()
        .ok_or(DBError::StaleCredentialState)?;
    let (current, _verified_caller) = lock_user_and_verify_caller_for_passkey_change_in_tx(
        conn,
        expected.uuid,
        expected.project_id,
        proof.grant.caller_session_id,
        expected.email.as_deref(),
        expected_password_enc,
        proof.deployment,
        proof.enclave_key,
        Utc::now().timestamp(),
    )?;
    verify_passkey_step_up_in_tx(conn, &current, proof)?;
    Ok(())
}

pub(crate) fn setup_db(url: String) -> Arc<dyn DBConnection + Send + Sync> {
    info!("Connecting to database...");
    let manager = ConnectionManager::<PgConnection>::new(url);

    let pool = Pool::builder()
        .max_size(20) // Increased from 1 to support concurrent operations
        .min_idle(Some(5)) // Keep 5 connections ready for faster response
        .connection_timeout(std::time::Duration::from_secs(30))
        .idle_timeout(Some(std::time::Duration::from_secs(600))) // 10 minutes
        .max_lifetime(Some(std::time::Duration::from_secs(1800))) // 30 minutes
        .test_on_check_out(true)
        .build(manager)
        .expect("Unable to build DB connection pool");

    info!("Connected to database with pool size: 20, min idle: 5");
    Arc::new(PostgresConnection { db: pool })
}

/// Disposable test processes must not exit while idle-refill workers are still
/// opening native libpq/OpenSSL connections. Production keeps its warm pool.
#[cfg(test)]
pub(crate) fn setup_test_db(url: String) -> Arc<dyn DBConnection + Send + Sync> {
    setup_test_db_with_pool_size(url, 20, std::time::Duration::from_secs(30))
}

#[cfg(test)]
pub(crate) fn setup_test_db_with_pool_size(
    url: String,
    max_size: u32,
    connection_timeout: std::time::Duration,
) -> Arc<dyn DBConnection + Send + Sync> {
    let manager = ConnectionManager::<PgConnection>::new(url);
    let pool = Pool::builder()
        .max_size(max_size)
        .min_idle(Some(0))
        .connection_timeout(connection_timeout)
        .idle_timeout(Some(std::time::Duration::from_secs(600)))
        .max_lifetime(Some(std::time::Duration::from_secs(1800)))
        .test_on_check_out(true)
        .build(manager)
        .expect("Unable to build disposable test DB connection pool");
    Arc::new(PostgresConnection { db: pool })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::project_settings::{AppleOAuthSettings, OAuthProviderSettings};
    use std::{
        thread,
        time::{Duration, Instant},
    };

    struct OAuthSettingsFixture {
        database_url: String,
        database: Arc<PostgresConnection>,
        project_id: i32,
        org: Org,
    }

    impl OAuthSettingsFixture {
        fn new() -> Self {
            let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
                .expect("requires an explicitly selected disposable migrated local database");
            let parsed = url::Url::parse(&database_url).expect("database URL must parse");
            assert!(matches!(
                parsed.host_str(),
                Some("127.0.0.1" | "localhost" | "[::1]")
            ));
            let pool = Pool::builder()
                .max_size(1)
                .min_idle(Some(0))
                .connection_timeout(Duration::from_secs(10))
                .build(ConnectionManager::<PgConnection>::new(database_url.clone()))
                .expect("disposable database must be available");
            let database = Arc::new(PostgresConnection { db: pool });
            let (org, project_id) = {
                let conn = &mut database.db.get().unwrap();
                let org = NewOrg::new(format!("oauth-settings-test-{}", Uuid::new_v4()))
                    .insert(conn)
                    .unwrap();
                let project = NewOrgProject::new(org.id, "OAuth settings test".to_string())
                    .insert(conn)
                    .unwrap();
                (org, project.id)
            };
            Self {
                database_url,
                database,
                project_id,
                org,
            }
        }

        fn stored(&self) -> OAuthSettings {
            self.database
                .get_project_oauth_settings(self.project_id)
                .unwrap()
                .unwrap()
        }
    }

    impl Drop for OAuthSettingsFixture {
        fn drop(&mut self) {
            if let Ok(mut conn) = self.database.db.get() {
                let _ = self.org.delete(&mut conn);
            }
        }
    }

    fn oauth_settings(additions: Option<Vec<String>>) -> OAuthSettings {
        let provider = OAuthProviderSettings {
            client_id: "test-client".to_string(),
            redirect_url: "https://customer.example/callback".to_string(),
            additional_redirect_urls: additions.clone(),
        };
        OAuthSettings {
            google_oauth_enabled: true,
            github_oauth_enabled: true,
            apple_oauth_enabled: true,
            google_oauth_settings: Some(provider.clone()),
            github_oauth_settings: Some(provider),
            apple_oauth_settings: Some(AppleOAuthSettings {
                client_id: "test-apple-client".to_string(),
                additional_native_client_ids: None,
                redirect_url: "https://customer.example/apple/callback".to_string(),
                additional_redirect_urls: additions,
                team_id: Some("ABCDEFGHIJ".to_string()),
                key_id: Some("1234567890".to_string()),
            }),
        }
    }

    fn assert_additions(settings: &OAuthSettings, expected: &[&str]) {
        let expected: Vec<String> = expected.iter().map(|value| (*value).to_string()).collect();
        for actual in [
            &settings
                .google_oauth_settings
                .as_ref()
                .unwrap()
                .additional_redirect_urls,
            &settings
                .github_oauth_settings
                .as_ref()
                .unwrap()
                .additional_redirect_urls,
            &settings
                .apple_oauth_settings
                .as_ref()
                .unwrap()
                .additional_redirect_urls,
        ] {
            assert_eq!(actual.as_ref(), Some(&expected));
        }
    }

    #[test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    fn db_oauth_settings_insert_preserve_replace_and_clear() {
        let fixture = OAuthSettingsFixture::new();
        assert!(fixture
            .database
            .get_project_oauth_settings(fixture.project_id)
            .unwrap()
            .is_none());
        let legacy = oauth_settings(None);
        fixture
            .database
            .update_project_oauth_settings(fixture.project_id, legacy.clone())
            .unwrap();
        assert_eq!(
            serde_json::to_value(fixture.stored()).unwrap(),
            serde_json::to_value(legacy).unwrap()
        );

        fixture
            .database
            .update_project_oauth_settings(
                fixture.project_id,
                oauth_settings(Some(vec!["https://first.example/callback".to_string()])),
            )
            .unwrap();
        for null in [false, true] {
            let mut update = serde_json::to_value(oauth_settings(None)).unwrap();
            if null {
                for provider in ["google", "github", "apple"] {
                    update[format!("{provider}_oauth_settings")]["additional_redirect_urls"] =
                        serde_json::Value::Null;
                }
            }
            update["google_oauth_settings"]["redirect_url"] =
                serde_json::json!("https://new-default.example/callback");
            let response = fixture
                .database
                .update_project_oauth_settings(
                    fixture.project_id,
                    serde_json::from_value(update).unwrap(),
                )
                .unwrap();
            let stored = fixture.stored();
            assert_additions(&stored, &["https://first.example/callback"]);
            assert_eq!(
                stored.google_oauth_settings.as_ref().unwrap().redirect_url,
                "https://new-default.example/callback"
            );
            assert_eq!(response.settings, serde_json::to_value(stored).unwrap());
        }
        for replacement in [vec!["https://replacement.example/callback"], vec![]] {
            fixture
                .database
                .update_project_oauth_settings(
                    fixture.project_id,
                    oauth_settings(Some(
                        replacement
                            .iter()
                            .map(|value| (*value).to_string())
                            .collect(),
                    )),
                )
                .unwrap();
            assert_additions(&fixture.stored(), &replacement);
            fixture
                .database
                .update_project_oauth_settings(fixture.project_id, oauth_settings(None))
                .unwrap();
            assert_additions(&fixture.stored(), &replacement);
        }
    }

    #[derive(diesel::QueryableByName)]
    struct BackendPid {
        #[diesel(sql_type = diesel::sql_types::Integer)]
        pid: i32,
    }

    #[test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    fn db_oauth_settings_native_audiences_preserve_replace_and_clear() {
        let fixture = OAuthSettingsFixture::new();
        for replacement in [vec!["com.example.dev"], vec!["com.example.beta"], vec![]] {
            let mut settings = oauth_settings(None);
            settings
                .apple_oauth_settings
                .as_mut()
                .unwrap()
                .additional_native_client_ids = Some(
                replacement
                    .iter()
                    .map(|value| (*value).to_string())
                    .collect(),
            );
            fixture
                .database
                .update_project_oauth_settings(fixture.project_id, settings)
                .unwrap();
            for null in [false, true] {
                let mut update = serde_json::to_value(oauth_settings(None)).unwrap();
                if null {
                    update["apple_oauth_settings"]["additional_native_client_ids"] =
                        serde_json::Value::Null;
                }
                fixture
                    .database
                    .update_project_oauth_settings(
                        fixture.project_id,
                        serde_json::from_value(update).unwrap(),
                    )
                    .unwrap();
                let stored = fixture.stored();
                let apple = stored.apple_oauth_settings.unwrap();
                assert_eq!(apple.additional_native_client_ids.unwrap(), replacement);
                assert_eq!(apple.client_id, "test-apple-client");
            }
        }
    }

    #[derive(diesel::QueryableByName)]
    struct WaitingForLock {
        #[diesel(sql_type = diesel::sql_types::Bool)]
        waiting: bool,
    }

    #[test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    fn db_oauth_settings_omission_waits_for_latest_committed_additions() {
        for initially_present in [false, true] {
            let fixture = OAuthSettingsFixture::new();
            if initially_present {
                fixture
                    .database
                    .update_project_oauth_settings(
                        fixture.project_id,
                        oauth_settings(Some(vec!["https://old.example/callback".to_string()])),
                    )
                    .unwrap();
            }
            let worker_pid = diesel::sql_query("SELECT pg_backend_pid() AS pid")
                .get_result::<BackendPid>(&mut fixture.database.db.get().unwrap())
                .unwrap()
                .pid;
            let mut writer = PgConnection::establish(&fixture.database_url).unwrap();
            let mut observer = PgConnection::establish(&fixture.database_url).unwrap();
            let worker = writer.transaction::<_, diesel::result::Error, _>(|conn| {
                use crate::models::schema::org_projects;
                org_projects::table.filter(org_projects::id.eq(fixture.project_id))
                    .select(org_projects::id).for_update().first::<i32>(conn)?;
                let mut additions = oauth_settings(Some(vec!["https://latest.example/callback".to_string()]));
                additions.apple_oauth_settings.as_mut().unwrap().additional_native_client_ids = Some(vec!["com.example.latest".to_string()]);
                let updated = NewProjectSetting::new_oauth_settings(fixture.project_id, additions).unwrap();
                if let Some(mut existing) = ProjectSetting::get_by_project_and_category(
                    conn, fixture.project_id, SettingCategory::OAuth,
                ).unwrap() {
                    existing.settings = updated.settings;
                    existing.update(conn).unwrap();
                } else {
                    updated.insert(conn).unwrap();
                }

                let database = fixture.database.clone();
                let project_id = fixture.project_id;
                let worker = thread::spawn(move || database.update_project_oauth_settings(project_id, oauth_settings(None)));
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    let waiting = diesel::sql_query("SELECT COALESCE((SELECT wait_event_type = 'Lock' FROM pg_stat_activity WHERE pid = $1), false) AS waiting")
                        .bind::<diesel::sql_types::Integer, _>(worker_pid)
                        .get_result::<WaitingForLock>(&mut observer).unwrap().waiting;
                    if waiting { break; }
                    assert!(Instant::now() < deadline, "older settings writer must wait for the uncommitted update");
                    thread::sleep(Duration::from_millis(10));
                }
                Ok(worker)
            }).unwrap();
            worker.join().unwrap().unwrap();
            assert_additions(&fixture.stored(), &["https://latest.example/callback"]);
            assert_eq!(
                fixture
                    .stored()
                    .apple_oauth_settings
                    .unwrap()
                    .additional_native_client_ids,
                Some(vec!["com.example.latest".to_string()])
            );
        }
    }
}

#[cfg(test)]
mod retryable_conflict_tests {
    use super::*;
    use diesel::result::{DatabaseErrorKind, Error as DieselError};

    fn deadlock() -> DieselError {
        DieselError::DatabaseError(
            DatabaseErrorKind::Unknown,
            Box::new("deadlock detected".to_owned()),
        )
    }

    fn serialization_failure() -> DieselError {
        DieselError::DatabaseError(
            DatabaseErrorKind::SerializationFailure,
            Box::new("could not serialize access due to concurrent update".to_owned()),
        )
    }

    fn unique_violation() -> DieselError {
        DieselError::DatabaseError(
            DatabaseErrorKind::UniqueViolation,
            Box::new("duplicate key value".to_owned()),
        )
    }

    /// Every wrapper a credential writer can surface a Diesel error through.
    fn wrapped(make: fn() -> DieselError) -> [DBError; 5] {
        [
            DBError::QueryError(make()),
            DBError::UserPasskeyError(UserPasskeyError::DatabaseError(make())),
            DBError::UserSeedWrappingError(UserSeedWrappingError::DatabaseError(make())),
            DBError::UserError(UserError::DatabaseError(make())),
            DBError::PasswordResetError(PasswordResetError::DatabaseError(make())),
        ]
    }

    #[test]
    fn deadlocks_and_serialization_failures_are_retryable_through_every_wrapper() {
        for err in wrapped(deadlock)
            .into_iter()
            .chain(wrapped(serialization_failure))
        {
            assert!(err.is_retryable_conflict(), "{err:?}");
        }
        for err in wrapped(unique_violation) {
            assert!(!err.is_retryable_conflict(), "{err:?}");
        }
        assert!(!DBError::StaleCredentialState.is_retryable_conflict());
    }
}
