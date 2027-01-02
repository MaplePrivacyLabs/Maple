use std::collections::HashSet;

use chrono::{DateTime, Utc};
use diesel::prelude::*;
use uuid::Uuid;

use crate::{
    auth_sessions::{
        AuthSessionRecord, RevocationReason, SessionBinding, SessionCategory,
        MANAGED_HOST_INACTIVITY_SECS, MANAGED_HOST_REFRESH_GRACE_SECS,
        MAX_ACTIVE_SESSIONS_PER_CATEGORY, STALE_SESSION_RETENTION_SECS, USER_REFRESH_GRACE_SECS,
    },
    db::DBError,
    models::{
        schema::{auth_sessions, remote_enrollment_records, users},
        users::User,
    },
    remote_enrollment::Binding as RemoteEnrollmentBinding,
    web::remote::AdmissionRecord,
};

#[derive(Clone, Queryable, Insertable, AsChangeset)]
#[diesel(table_name = auth_sessions)]
pub struct AuthSessionRow {
    pub session_id: Uuid,
    pub user_id: Uuid,
    pub project_id: i32,
    pub category: String,
    pub host_public_key: Option<String>,
    pub revision: i64,
    pub active_refresh_jti: Uuid,
    pub expires_at: i64,
    pub revoked_at: Option<i64>,
    pub ciphertext: Vec<u8>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Insertable)]
#[diesel(table_name = auth_sessions)]
pub struct NewAuthSessionRow {
    pub session_id: Uuid,
    pub user_id: Uuid,
    pub project_id: i32,
    pub category: String,
    pub host_public_key: Option<String>,
    pub revision: i64,
    pub active_refresh_jti: Uuid,
    pub expires_at: i64,
    pub revoked_at: Option<i64>,
    pub ciphertext: Vec<u8>,
}

impl NewAuthSessionRow {
    pub fn from_sealed(record: &AuthSessionRecord, ciphertext: Vec<u8>) -> Result<Self, DBError> {
        let revision = i64::try_from(record.revision).map_err(|_| DBError::InvalidSessionState)?;
        Ok(Self {
            session_id: record.session_id,
            user_id: record.user_id,
            project_id: record.project_id,
            category: record.category.as_str().to_owned(),
            host_public_key: record.host_public_key.clone(),
            revision,
            active_refresh_jti: record.active_refresh_jti,
            expires_at: record.effective_expiry(),
            revoked_at: record.revoked_at,
            ciphertext,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserRefreshOutcome {
    Refreshed(Box<AuthSessionRecord>),
    ReuseDetectedRevoked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagedHostRefreshOutcome {
    Rotated(Box<AuthSessionRecord>),
    ReuseDetectedRevoked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevokeSessionOutcome {
    Revoked(i64),
    AlreadyRevoked(i64),
    NotFound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevokeAnySessionOutcome {
    Revoked {
        category: SessionCategory,
        revoked_at: i64,
    },
    AlreadyRevoked {
        category: SessionCategory,
        revoked_at: i64,
    },
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UserSessionRevocationScope {
    MatchingPasskeyLookupHash(String),
    AllActive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevokeOtherSessionsOutcome {
    pub revoked_count: u64,
    pub revoked_user_count: u64,
    pub revoked_managed_host_count: u64,
    pub revoked_at: i64,
}

#[derive(Debug, Clone, Copy)]
pub enum PasswordResetRevocationMode<'a> {
    /// Non-destructive password change or seed-preserving password reset: marks
    /// active sessions revoked with `RevocationReason::PasswordChanged`
    /// (preserving 90-day audit history) and removes only managed-host relay
    /// leases and admissions targeting those managed hosts.
    PreserveAudit {
        project_id: i32,
        deployment: &'a str,
        enclave_key: &'a [u8],
    },
    /// Destructive password reset: deletes all durable auth sessions and all
    /// remote enrollment records for the user. Carries the deployment and
    /// enclave key so unreadable rows can be counted before they disappear.
    Destructive {
        deployment: &'a str,
        enclave_key: &'a [u8],
    },
}

/// Proof that a caller's durable `user` session row was locked `FOR UPDATE`,
/// AEAD-opened, and verified active under `users FOR UPDATE` earlier in the
/// same transaction, before any self-revocation or credential write.
///
/// Only [`AuthSessionRow::verify_active_caller_user_session_in_tx`] constructs
/// this type, allowing self-revoking mutations to carry verified caller
/// authorization into replacement session insertion without re-checking the
/// now-revoked caller row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedCallerUserSession {
    session_id: Uuid,
    user_id: Uuid,
    project_id: i32,
}

impl VerifiedCallerUserSession {
    pub const fn session_id(&self) -> Uuid {
        self.session_id
    }

    pub const fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub const fn project_id(&self) -> i32 {
        self.project_id
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserSessionIssuanceGuard {
    /// Ordinary fresh login, registration, OAuth callback, or post-password-change
    /// issuance with no prior session or token precondition to re-verify.
    None,
    /// Caller's durable session was already locked and verified active under
    /// `users FOR UPDATE` before self-revocation in the same transaction.
    VerifiedCallerSession(VerifiedCallerUserSession),
    /// Transparent upgrade of a legacy stateless user refresh token into a
    /// durable `auth_sessions` row; re-verifies `users.legacy_tokens_revoked_before`
    /// under the locked `users` row so concurrent revocation cannot race.
    LegacyRefresh { issued_at: Option<i64> },
    /// Redemption of a short-lived native-handoff grant; re-verifies the
    /// issuing durable user session (or legacy cutoff + policy when issued
    /// without a `sid`) under the locked `users` row so concurrent revocation
    /// cannot race.
    NativeHandoff {
        issuing_user_sid: Option<Uuid>,
        allow_legacy_without_sid: bool,
        issued_at: Option<i64>,
    },
}

#[derive(Debug, Clone, Default)]
pub struct HostKeyGrantSummary {
    pub any_managed_host_record: bool,
    pub active_owner_user_ids: HashSet<Uuid>,
    pub all_owner_user_ids: HashSet<Uuid>,
    /// Set when at least one row whose plaintext `host_public_key` matches the
    /// queried key cannot be opened. Callers must treat this as an explicit
    /// denial for the key; an unreadable row never establishes ownership.
    pub has_unreadable_record: bool,
}

impl HostKeyGrantSummary {
    pub fn from_rows(
        rows: &[AuthSessionRow],
        host_public_key: &str,
        deployment: &str,
        enclave_key: &[u8],
        now: i64,
    ) -> Self {
        let mut summary = Self::default();
        for row in rows {
            let binding = SessionBinding {
                session_id: row.session_id,
                user_id: row.user_id,
                project_id: row.project_id,
                deployment,
                category: SessionCategory::ManagedWorkHost,
            };
            let Ok(record) = binding.open(enclave_key, &row.ciphertext) else {
                // Any unreadable row still claiming the queried key (per its
                // untrusted plaintext hint) forces an explicit denial. The
                // row's owner id is never trusted or recorded.
                if row.host_public_key.as_deref() == Some(host_public_key) {
                    summary.has_unreadable_record = true;
                    crate::unreadable_sessions::record_unreadable_skipped();
                }
                continue;
            };
            if record.host_public_key.as_deref() != Some(host_public_key) {
                continue;
            }
            summary.any_managed_host_record = true;
            summary.all_owner_user_ids.insert(record.user_id);
            if record.is_active(now) {
                summary.active_owner_user_ids.insert(record.user_id);
            }
        }
        summary
    }
}

fn map_insert_error(err: diesel::result::Error) -> DBError {
    match err {
        diesel::result::Error::DatabaseError(
            diesel::result::DatabaseErrorKind::UniqueViolation,
            _,
        ) => DBError::AuthSessionAlreadyExists,
        other => DBError::QueryError(other),
    }
}

#[allow(clippy::too_many_arguments)]
fn prune_and_enforce_capacity(
    conn: &mut PgConnection,
    user_id: Uuid,
    project_id: i32,
    deployment: &str,
    enclave_key: &[u8],
    category: SessionCategory,
    now: i64,
) -> Result<(), DBError> {
    let retention_cutoff = now.saturating_sub(STALE_SESSION_RETENTION_SECS);
    diesel::delete(
        auth_sessions::table
            .filter(auth_sessions::user_id.eq(user_id))
            .filter(auth_sessions::category.eq(category.as_str()))
            .filter(
                auth_sessions::expires_at
                    .le(retention_cutoff)
                    .or(auth_sessions::revoked_at.le(retention_cutoff)),
            ),
    )
    .execute(conn)?;

    let active_count = auth_sessions::table
        .filter(auth_sessions::user_id.eq(user_id))
        .filter(auth_sessions::category.eq(category.as_str()))
        .filter(auth_sessions::revoked_at.is_null())
        .filter(auth_sessions::expires_at.gt(now))
        .count()
        .get_result::<i64>(conn)?;
    if active_count >= MAX_ACTIVE_SESSIONS_PER_CATEGORY {
        match category {
            SessionCategory::User => {
                // LRU-evict the oldest active user rows rather than locking the
                // account out, marking them revoked so 90-day session history
                // preserves the eviction audit trail.
                let to_evict = active_count - (MAX_ACTIVE_SESSIONS_PER_CATEGORY - 1);
                let victims = auth_sessions::table
                    .filter(auth_sessions::user_id.eq(user_id))
                    .filter(auth_sessions::category.eq(SessionCategory::User.as_str()))
                    .filter(auth_sessions::revoked_at.is_null())
                    .filter(auth_sessions::expires_at.gt(now))
                    .order((
                        auth_sessions::updated_at.asc(),
                        auth_sessions::created_at.asc(),
                        auth_sessions::session_id.asc(),
                    ))
                    .limit(to_evict)
                    .for_update()
                    .load::<AuthSessionRow>(conn)?;
                for victim in victims {
                    let binding = SessionBinding {
                        session_id: victim.session_id,
                        user_id,
                        project_id,
                        deployment,
                        category: SessionCategory::User,
                    };
                    if let Ok(mut record) = binding.open(enclave_key, &victim.ciphertext) {
                        record.revoked_at = Some(now);
                        record.revocation_reason = Some(RevocationReason::SessionLimitEvicted);
                        record.previous_refresh_jti = None;
                        record.previous_refresh_grace_until = None;
                        record.revision = record
                            .revision
                            .checked_add(1)
                            .ok_or(DBError::InvalidSessionState)?;
                        let new_revision = i64::try_from(record.revision)
                            .map_err(|_| DBError::InvalidSessionState)?;
                        let ciphertext = binding
                            .seal(enclave_key, &record)
                            .map_err(DBError::EncryptionError)?;
                        diesel::update(auth_sessions::table.find(victim.session_id))
                            .set((
                                auth_sessions::revision.eq(new_revision),
                                auth_sessions::revoked_at.eq(Some(now)),
                                auth_sessions::ciphertext.eq(ciphertext),
                                auth_sessions::updated_at.eq(diesel::dsl::now),
                            ))
                            .execute(conn)?;
                    } else {
                        diesel::delete(auth_sessions::table.find(victim.session_id))
                            .execute(conn)?;
                    }
                }
            }
            SessionCategory::ManagedWorkHost => {
                return Err(DBError::AuthSessionCapacity);
            }
        }
    }
    Ok(())
}

/// Delete remote enrollment device/window/admission rows for `host_public_key`
/// ONLY if no other unrevoked, unexpired `managed_work_host` session exists for
/// `(user_id, host_public_key)`.
#[allow(clippy::too_many_arguments)]
fn delete_host_relay_leases_if_no_other_active_grant(
    conn: &mut PgConnection,
    user_id: Uuid,
    project_id: i32,
    deployment: &str,
    enclave_key: &[u8],
    revoked_session_id: Uuid,
    host_public_key: &str,
    now: i64,
) -> Result<(), DBError> {
    let siblings = auth_sessions::table
        .filter(auth_sessions::user_id.eq(user_id))
        .filter(auth_sessions::category.eq(SessionCategory::ManagedWorkHost.as_str()))
        .filter(auth_sessions::host_public_key.eq(host_public_key))
        .filter(auth_sessions::session_id.ne(revoked_session_id))
        .load::<AuthSessionRow>(conn)?;

    for sibling in siblings {
        let binding = SessionBinding {
            session_id: sibling.session_id,
            user_id,
            project_id,
            deployment,
            category: SessionCategory::ManagedWorkHost,
        };
        if let Ok(record) = binding.open(enclave_key, &sibling.ciphertext) {
            if record.is_active(now) && record.host_public_key.as_deref() == Some(host_public_key) {
                // Another active grant for this reauthorized host exists; preserve its lease.
                return Ok(());
            }
        }
    }

    diesel::delete(
        remote_enrollment_records::table
            .filter(remote_enrollment_records::user_id.eq(user_id))
            .filter(remote_enrollment_records::kind.eq_any(["device", "window"]))
            .filter(remote_enrollment_records::record_id.eq(host_public_key)),
    )
    .execute(conn)?;

    let admissions = remote_enrollment_records::table
        .filter(remote_enrollment_records::user_id.eq(user_id))
        .filter(remote_enrollment_records::kind.eq("admission"))
        .load::<crate::models::remote_enrollment::Record>(conn)?;

    for row in admissions {
        let binding = RemoteEnrollmentBinding {
            account: user_id,
            project: project_id,
            deployment,
            kind: "admission",
            id: &row.record_id,
        };
        if let Ok(admission) = binding.open::<AdmissionRecord>(enclave_key, &row.ciphertext) {
            if admission.execution == host_public_key {
                diesel::delete(
                    remote_enrollment_records::table
                        .find((row.user_id, &row.kind, &row.record_id))
                        .filter(remote_enrollment_records::nonce.eq(row.nonce))
                        .filter(remote_enrollment_records::ciphertext.eq(&row.ciphertext)),
                )
                .execute(conn)?;
            }
        }
    }

    Ok(())
}

/// Delete every relay enrollment record (device, window, admission) owned by
/// `user_id`. Used when an account-wide revocation leaves the user with no
/// active managed-host grant (or deletes an unreadable managed-host row), so
/// no relay lease can outlive the grants that authorized it.
fn wipe_remote_enrollment_records_in_tx(
    conn: &mut PgConnection,
    user_id: Uuid,
) -> Result<(), DBError> {
    diesel::delete(
        remote_enrollment_records::table
            .filter(remote_enrollment_records::user_id.eq(user_id))
            .filter(remote_enrollment_records::kind.eq_any(["device", "window", "admission"])),
    )
    .execute(conn)?;
    Ok(())
}

/// True when at least one readable, still-active managed-host grant remains
/// for `(user_id, project_id)`. Unreadable rows are treated as non-grants;
/// bulk revocation paths delete those in the same transaction first.
fn has_active_managed_host_grant_in_tx(
    conn: &mut PgConnection,
    user_id: Uuid,
    project_id: i32,
    deployment: &str,
    enclave_key: &[u8],
    now: i64,
) -> Result<bool, DBError> {
    let rows = auth_sessions::table
        .filter(auth_sessions::user_id.eq(user_id))
        .filter(auth_sessions::project_id.eq(project_id))
        .filter(auth_sessions::category.eq(SessionCategory::ManagedWorkHost.as_str()))
        .load::<AuthSessionRow>(conn)?;
    for row in rows {
        let binding = SessionBinding {
            session_id: row.session_id,
            user_id,
            project_id,
            deployment,
            category: SessionCategory::ManagedWorkHost,
        };
        if let Ok(record) = binding.open(enclave_key, &row.ciphertext) {
            if record.is_active(now) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Count rows that fail to open for the destructive wipe. In-scope means
/// every row of the user; the destructive reset is not selective.
fn count_unreadable_rows_in_tx(
    rows: &[AuthSessionRow],
    user_id: Uuid,
    deployment: &str,
    enclave_key: &[u8],
) -> u64 {
    let mut unreadable = 0u64;
    for row in rows {
        let Some(category) = SessionCategory::from_str_strict(&row.category) else {
            unreadable += 1;
            continue;
        };
        let binding = SessionBinding {
            session_id: row.session_id,
            user_id,
            project_id: row.project_id,
            deployment,
            category,
        };
        if binding.open(enclave_key, &row.ciphertext).is_err() {
            unreadable += 1;
        }
    }
    unreadable
}

impl AuthSessionRow {
    pub fn get(conn: &mut PgConnection, session_id: Uuid) -> Result<Option<Self>, DBError> {
        auth_sessions::table
            .find(session_id)
            .first(conn)
            .optional()
            .map_err(Into::into)
    }

    /// Queries `auth_sessions` globally by `host_public_key` using
    /// `auth_sessions_host_key_global`:
    /// 1. Loads every unrevoked (`revoked_at IS NULL`) row so no active grant
    ///    can ever be shadowed by superseded historical rows.
    /// 2. Loads up to 64 distinct historical owners (`revoked_at IS NOT NULL`,
    ///    one latest row per `user_id` via `DISTINCT ON (user_id)`) so
    ///    ownership history and cross-account reuse blocks remain complete
    ///    even after >128 superseded/revoked grants.
    ///
    /// Callers must AEAD-open each row with its own
    /// `(session_id, user_id, project_id, deployment, ManagedWorkHost)` binding
    /// before trusting any field.
    pub fn list_by_host_public_key_global(
        conn: &mut PgConnection,
        host_public_key: &str,
    ) -> Result<Vec<Self>, DBError> {
        let mut rows = auth_sessions::table
            .filter(auth_sessions::host_public_key.eq(host_public_key))
            .filter(auth_sessions::revoked_at.is_null())
            .load::<Self>(conn)?;

        let mut revoked_owners = auth_sessions::table
            .filter(auth_sessions::host_public_key.eq(host_public_key))
            .filter(auth_sessions::revoked_at.is_not_null())
            .distinct_on(auth_sessions::user_id)
            .order((
                auth_sessions::user_id.asc(),
                auth_sessions::updated_at.desc(),
                auth_sessions::created_at.desc(),
                auth_sessions::session_id.asc(),
            ))
            .limit(64)
            .load::<Self>(conn)?;

        rows.append(&mut revoked_owners);
        Ok(rows)
    }

    /// Summarizes all authenticated `managed_work_host` records for
    /// `host_public_key` across all accounts.
    pub fn inspect_host_key_grants_in_tx(
        conn: &mut PgConnection,
        host_public_key: &str,
        deployment: &str,
        enclave_key: &[u8],
        now: i64,
    ) -> Result<HostKeyGrantSummary, DBError> {
        let rows = Self::list_by_host_public_key_global(conn, host_public_key)?;
        Ok(HostKeyGrantSummary::from_rows(
            &rows,
            host_public_key,
            deployment,
            enclave_key,
            now,
        ))
    }

    /// Re-verifies inside an active transaction (after locking `users FOR UPDATE`)
    /// that a `managed_work_host` grant is still active and bound to
    /// `expected_host_public_key`.
    #[allow(clippy::too_many_arguments)]
    pub fn verify_managed_host_active_in_tx(
        conn: &mut PgConnection,
        session_id: Uuid,
        user_id: Uuid,
        project_id: i32,
        expected_host_public_key: &str,
        deployment: &str,
        enclave_key: &[u8],
        now: i64,
    ) -> Result<(), DBError> {
        let row = auth_sessions::table
            .find(session_id)
            .first::<Self>(conn)
            .optional()?
            .ok_or(DBError::InvalidSessionState)?;
        if row.user_id != user_id
            || row.project_id != project_id
            || row.category != SessionCategory::ManagedWorkHost.as_str()
        {
            return Err(DBError::InvalidSessionState);
        }
        let binding = SessionBinding {
            session_id,
            user_id,
            project_id,
            deployment,
            category: SessionCategory::ManagedWorkHost,
        };
        let record = binding
            .open(enclave_key, &row.ciphertext)
            .map_err(|_| DBError::InvalidSessionState)?;
        if record.host_public_key.as_deref() != Some(expected_host_public_key)
            || !record.is_active(now)
        {
            return Err(DBError::InvalidSessionState);
        }
        Ok(())
    }

    pub fn list_for_user_and_category(
        conn: &mut PgConnection,
        user_id: Uuid,
        category: SessionCategory,
        now: i64,
    ) -> Result<Vec<Self>, DBError> {
        const TOTAL_LIMIT: i64 = 128;
        let mut active = auth_sessions::table
            .filter(auth_sessions::user_id.eq(user_id))
            .filter(auth_sessions::category.eq(category.as_str()))
            .filter(auth_sessions::revoked_at.is_null())
            .filter(auth_sessions::expires_at.gt(now))
            .order((
                auth_sessions::updated_at.desc(),
                auth_sessions::created_at.desc(),
            ))
            .load::<Self>(conn)?;
        let remaining = TOTAL_LIMIT.saturating_sub(i64::try_from(active.len()).unwrap_or(i64::MAX));
        if remaining > 0 {
            let mut inactive = auth_sessions::table
                .filter(auth_sessions::user_id.eq(user_id))
                .filter(auth_sessions::category.eq(category.as_str()))
                .filter(
                    auth_sessions::revoked_at
                        .is_not_null()
                        .or(auth_sessions::expires_at.le(now)),
                )
                .order((
                    auth_sessions::updated_at.desc(),
                    auth_sessions::created_at.desc(),
                ))
                .limit(remaining)
                .load::<Self>(conn)?;
            active.append(&mut inactive);
        }
        Ok(active)
    }

    pub fn list_all_for_user(
        conn: &mut PgConnection,
        user_id: Uuid,
        now: i64,
    ) -> Result<Vec<Self>, DBError> {
        const TOTAL_LIMIT: i64 = 256;
        let mut active = auth_sessions::table
            .filter(auth_sessions::user_id.eq(user_id))
            .filter(auth_sessions::revoked_at.is_null())
            .filter(auth_sessions::expires_at.gt(now))
            .order((
                auth_sessions::updated_at.desc(),
                auth_sessions::created_at.desc(),
            ))
            .load::<Self>(conn)?;
        let remaining = TOTAL_LIMIT.saturating_sub(i64::try_from(active.len()).unwrap_or(i64::MAX));
        if remaining > 0 {
            let mut inactive = auth_sessions::table
                .filter(auth_sessions::user_id.eq(user_id))
                .filter(
                    auth_sessions::revoked_at
                        .is_not_null()
                        .or(auth_sessions::expires_at.le(now)),
                )
                .order((
                    auth_sessions::updated_at.desc(),
                    auth_sessions::created_at.desc(),
                ))
                .limit(remaining)
                .load::<Self>(conn)?;
            active.append(&mut inactive);
        }
        Ok(active)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_user_session(
        conn: &mut PgConnection,
        deployment: &str,
        enclave_key: &[u8],
        row: &NewAuthSessionRow,
        guard: UserSessionIssuanceGuard,
        now: i64,
    ) -> Result<Self, DBError> {
        conn.transaction(|conn| {
            Self::insert_user_session_in_tx(conn, deployment, enclave_key, row, guard, now)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_user_session_in_tx(
        conn: &mut PgConnection,
        deployment: &str,
        enclave_key: &[u8],
        row: &NewAuthSessionRow,
        guard: UserSessionIssuanceGuard,
        now: i64,
    ) -> Result<Self, DBError> {
        let (db_project_id, legacy_tokens_revoked_before) = users::table
            .filter(users::uuid.eq(row.user_id))
            .select((users::project_id, users::legacy_tokens_revoked_before))
            .for_update()
            .first::<(i32, Option<i64>)>(conn)
            .optional()?
            .ok_or(DBError::UserNotFound)?;
        if db_project_id != row.project_id {
            return Err(DBError::InvalidSessionState);
        }
        match guard {
            UserSessionIssuanceGuard::None => {}
            UserSessionIssuanceGuard::VerifiedCallerSession(verified) => {
                if verified.user_id != row.user_id || verified.project_id != row.project_id {
                    return Err(DBError::InvalidSessionState);
                }
            }
            UserSessionIssuanceGuard::LegacyRefresh { issued_at } => {
                if let Some(cutoff) = legacy_tokens_revoked_before {
                    if issued_at.is_none_or(|iat| iat < cutoff) {
                        return Err(DBError::InvalidSessionState);
                    }
                }
            }
            UserSessionIssuanceGuard::NativeHandoff {
                issuing_user_sid,
                allow_legacy_without_sid,
                issued_at,
            } => {
                if let Some(usid) = issuing_user_sid {
                    let issuing_row = auth_sessions::table
                        .find(usid)
                        .for_update()
                        .first::<Self>(conn)
                        .optional()?
                        .ok_or(DBError::InvalidSessionState)?;
                    if issuing_row.user_id != row.user_id
                        || issuing_row.project_id != row.project_id
                        || issuing_row.category != SessionCategory::User.as_str()
                    {
                        return Err(DBError::InvalidSessionState);
                    }
                    let issuing_binding = SessionBinding {
                        session_id: usid,
                        user_id: row.user_id,
                        project_id: row.project_id,
                        deployment,
                        category: SessionCategory::User,
                    };
                    let issuing_record = issuing_binding
                        .open(enclave_key, &issuing_row.ciphertext)
                        .map_err(|_| DBError::InvalidSessionState)?;
                    if !issuing_record.is_active(now) {
                        return Err(DBError::InvalidSessionState);
                    }
                } else {
                    if !allow_legacy_without_sid {
                        return Err(DBError::InvalidSessionState);
                    }
                    if let Some(cutoff) = legacy_tokens_revoked_before {
                        if issued_at.is_none_or(|iat| iat < cutoff) {
                            return Err(DBError::InvalidSessionState);
                        }
                    }
                }
            }
        }
        prune_and_enforce_capacity(
            conn,
            row.user_id,
            row.project_id,
            deployment,
            enclave_key,
            SessionCategory::User,
            now,
        )?;
        diesel::insert_into(auth_sessions::table)
            .values(row)
            .get_result(conn)
            .map_err(map_insert_error)
    }

    /// Atomically verifies that `issuing_user_sid` is still active and
    /// unrevoked, enforces capacity, and inserts the single-use managed-host
    /// session (`session_id == grant_id`).
    #[allow(clippy::too_many_arguments)]
    pub fn redeem_managed_host_atomic(
        conn: &mut PgConnection,
        issuing_user_sid: Uuid,
        user_id: Uuid,
        expected_project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        new_row: &NewAuthSessionRow,
        now: i64,
    ) -> Result<Self, DBError> {
        conn.transaction(|conn| {
            let db_project_id = users::table
                .filter(users::uuid.eq(user_id))
                .select(users::project_id)
                .for_update()
                .first::<i32>(conn)
                .optional()?
                .ok_or(DBError::UserNotFound)?;
            if db_project_id != expected_project_id {
                return Err(DBError::InvalidSessionState);
            }

            let issuing_row = auth_sessions::table
                .find(issuing_user_sid)
                .for_update()
                .first::<Self>(conn)
                .optional()?
                .ok_or(DBError::InvalidSessionState)?;
            if issuing_row.user_id != user_id
                || issuing_row.project_id != expected_project_id
                || issuing_row.category != SessionCategory::User.as_str()
            {
                return Err(DBError::InvalidSessionState);
            }
            let issuing_binding = SessionBinding {
                session_id: issuing_user_sid,
                user_id,
                project_id: expected_project_id,
                deployment,
                category: SessionCategory::User,
            };
            let issuing_record = issuing_binding
                .open(enclave_key, &issuing_row.ciphertext)
                .map_err(|_| DBError::InvalidSessionState)?;
            if !issuing_record.is_active(now) {
                return Err(DBError::InvalidSessionState);
            }

            let host_public_key = new_row
                .host_public_key
                .as_deref()
                .ok_or(DBError::InvalidSessionState)?;
            let global_grants = Self::inspect_host_key_grants_in_tx(
                conn,
                host_public_key,
                deployment,
                enclave_key,
                now,
            )?;
            if global_grants
                .all_owner_user_ids
                .iter()
                .any(|owner| *owner != user_id)
            {
                return Err(DBError::RemoteEnrollmentForbidden);
            }

            // Reauthorizing the same (user_id, host_public_key) supersedes any
            // prior active managed-host grants atomically without deleting the
            // host's remote_enrollment_records relay lease.
            let prior_rows = auth_sessions::table
                .filter(auth_sessions::user_id.eq(user_id))
                .filter(auth_sessions::category.eq(SessionCategory::ManagedWorkHost.as_str()))
                .filter(auth_sessions::host_public_key.eq(host_public_key))
                .for_update()
                .load::<Self>(conn)?;
            for prior in prior_rows {
                if prior.project_id != expected_project_id || prior.session_id == new_row.session_id
                {
                    continue;
                }
                let prior_binding = SessionBinding {
                    session_id: prior.session_id,
                    user_id,
                    project_id: expected_project_id,
                    deployment,
                    category: SessionCategory::ManagedWorkHost,
                };
                let Ok(mut prior_record) = prior_binding.open(enclave_key, &prior.ciphertext)
                else {
                    continue;
                };
                if prior_record.host_public_key.as_deref() != Some(host_public_key)
                    || !prior_record.is_active(now)
                {
                    continue;
                }
                prior_record.revoked_at = Some(now);
                prior_record.revocation_reason = Some(RevocationReason::UserRevokedHost);
                prior_record.previous_refresh_jti = None;
                prior_record.previous_refresh_grace_until = None;
                prior_record.revision = prior_record
                    .revision
                    .checked_add(1)
                    .ok_or(DBError::InvalidSessionState)?;
                let new_revision = i64::try_from(prior_record.revision)
                    .map_err(|_| DBError::InvalidSessionState)?;
                let ciphertext = prior_binding
                    .seal(enclave_key, &prior_record)
                    .map_err(DBError::EncryptionError)?;
                diesel::update(auth_sessions::table.find(prior.session_id))
                    .set((
                        auth_sessions::revision.eq(new_revision),
                        auth_sessions::revoked_at.eq(Some(now)),
                        auth_sessions::ciphertext.eq(ciphertext),
                        auth_sessions::updated_at.eq(diesel::dsl::now),
                    ))
                    .execute(conn)?;
            }

            prune_and_enforce_capacity(
                conn,
                user_id,
                expected_project_id,
                deployment,
                enclave_key,
                SessionCategory::ManagedWorkHost,
                now,
            )?;
            diesel::insert_into(auth_sessions::table)
                .values(new_row)
                .get_result(conn)
                .map_err(map_insert_error)
        })
    }

    /// Refreshes an ordinary durable `user` session with RFC 9700 refresh-token
    /// reuse detection and a bounded 60-second idempotent grace window for
    /// concurrent multi-tab refresh races.
    ///
    /// During the 60-second grace window, a concurrent retry presenting
    /// `previous_refresh_jti` converges onto the already-rotated
    /// `active_refresh_jti` without extending the grace deadline. Any replay of
    /// an older `jti` — or of `previous_refresh_jti` once the grace window
    /// expires — revokes the entire session with
    /// `RevocationReason::RefreshReuseDetected`.
    ///
    /// Lock order: credential writers lock `users` first and `auth_sessions`
    /// last. Refresh is the one exception and is safe because it locks only
    /// this session's `auth_sessions` row and never `users`, `user_passkeys`,
    /// or `user_seed_wrappings`, so it cannot close a wait cycle with them. A
    /// revocation that commits first makes this refresh fail; a refresh that
    /// commits first is revoked by the writer that follows.
    #[allow(clippy::too_many_arguments)]
    pub fn refresh_user_session_atomic(
        conn: &mut PgConnection,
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
        conn.transaction(|conn| {
            let row = auth_sessions::table
                .find(session_id)
                .for_update()
                .first::<Self>(conn)
                .optional()?
                .ok_or(DBError::InvalidSessionState)?;
            if row.user_id != user_id
                || row.project_id != project_id
                || row.category != SessionCategory::User.as_str()
            {
                return Err(DBError::InvalidSessionState);
            }
            let binding = SessionBinding {
                session_id,
                user_id,
                project_id,
                deployment,
                category: SessionCategory::User,
            };
            let mut record = binding
                .open(enclave_key, &row.ciphertext)
                .map_err(|_| DBError::InvalidSessionState)?;
            if !record.is_active(now) {
                return Err(DBError::InvalidSessionState);
            }

            let is_normal_rotation = presented_refresh_jti == record.active_refresh_jti;
            let is_grace_retry = !is_normal_rotation
                && record.previous_refresh_jti == Some(presented_refresh_jti)
                && record
                    .previous_refresh_grace_until
                    .is_some_and(|until| now <= until);

            if is_grace_retry {
                // Multi-tab / dropped-response grace: return the already-rotated
                // active_refresh_jti without extending previous_refresh_grace_until
                // so racing tabs converge on one jti and post-grace replay still
                // revokes the session.
                return Ok(UserRefreshOutcome::Refreshed(Box::new(record)));
            }

            if !is_normal_rotation {
                record.revoked_at = Some(now);
                record.revocation_reason = Some(RevocationReason::RefreshReuseDetected);
                record.previous_refresh_jti = None;
                record.previous_refresh_grace_until = None;
                record.revision = record
                    .revision
                    .checked_add(1)
                    .ok_or(DBError::InvalidSessionState)?;
                let new_revision =
                    i64::try_from(record.revision).map_err(|_| DBError::InvalidSessionState)?;
                let ciphertext = binding
                    .seal(enclave_key, &record)
                    .map_err(DBError::EncryptionError)?;

                diesel::update(auth_sessions::table.find(session_id))
                    .set((
                        auth_sessions::revision.eq(new_revision),
                        auth_sessions::revoked_at.eq(Some(now)),
                        auth_sessions::ciphertext.eq(ciphertext),
                        auth_sessions::updated_at.eq(diesel::dsl::now),
                    ))
                    .execute(conn)?;
                return Ok(UserRefreshOutcome::ReuseDetectedRevoked);
            }

            record.previous_refresh_jti = Some(record.active_refresh_jti);
            record.previous_refresh_grace_until = Some(now.saturating_add(USER_REFRESH_GRACE_SECS));
            record.active_refresh_jti = new_refresh_jti;
            record.last_refreshed_at = now;
            record.inactivity_expires_at = now.saturating_add(refresh_ttl_secs);
            record.revision = record
                .revision
                .checked_add(1)
                .ok_or(DBError::InvalidSessionState)?;
            let new_revision =
                i64::try_from(record.revision).map_err(|_| DBError::InvalidSessionState)?;
            let ciphertext = binding
                .seal(enclave_key, &record)
                .map_err(DBError::EncryptionError)?;

            diesel::update(auth_sessions::table.find(session_id))
                .set((
                    auth_sessions::revision.eq(new_revision),
                    auth_sessions::active_refresh_jti.eq(record.active_refresh_jti),
                    auth_sessions::expires_at.eq(record.effective_expiry()),
                    auth_sessions::ciphertext.eq(ciphertext),
                    auth_sessions::updated_at.eq(diesel::dsl::now),
                ))
                .execute(conn)?;

            Ok(UserRefreshOutcome::Refreshed(Box::new(record)))
        })
    }

    /// Refreshes a `managed_work_host` grant with strict RFC 9700 §4.14.2
    /// refresh-token reuse detection. On reuse, revokes the entire grant and
    /// clears relay leases if no other active grant exists for the host key.
    #[allow(clippy::too_many_arguments)]
    pub fn refresh_managed_host_atomic(
        conn: &mut PgConnection,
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
        conn.transaction(|conn| {
            users::table
                .filter(users::uuid.eq(user_id))
                .select(users::id)
                .for_update()
                .first::<i32>(conn)?;

            let row = auth_sessions::table
                .find(session_id)
                .for_update()
                .first::<Self>(conn)
                .optional()?
                .ok_or(DBError::InvalidSessionState)?;
            if row.user_id != user_id
                || row.project_id != project_id
                || row.category != SessionCategory::ManagedWorkHost.as_str()
            {
                return Err(DBError::InvalidSessionState);
            }
            let binding = SessionBinding {
                session_id,
                user_id,
                project_id,
                deployment,
                category: SessionCategory::ManagedWorkHost,
            };
            let mut record = binding
                .open(enclave_key, &row.ciphertext)
                .map_err(|_| DBError::InvalidSessionState)?;
            if record.host_public_key.as_deref() != Some(expected_host_public_key)
                || !record.is_active(now)
            {
                return Err(DBError::InvalidSessionState);
            }

            let is_normal_rotation = presented_refresh_jti == record.active_refresh_jti;
            let is_single_step_grace_recovery = !is_normal_rotation
                && record.previous_refresh_jti == Some(presented_refresh_jti)
                && record
                    .previous_refresh_grace_until
                    .is_some_and(|until| now <= until);

            if !is_normal_rotation && !is_single_step_grace_recovery {
                record.revoked_at = Some(now);
                record.revocation_reason = Some(RevocationReason::RefreshReuseDetected);
                record.previous_refresh_jti = None;
                record.previous_refresh_grace_until = None;
                record.revision = record
                    .revision
                    .checked_add(1)
                    .ok_or(DBError::InvalidSessionState)?;
                let new_revision =
                    i64::try_from(record.revision).map_err(|_| DBError::InvalidSessionState)?;
                let ciphertext = binding
                    .seal(enclave_key, &record)
                    .map_err(DBError::EncryptionError)?;

                diesel::update(auth_sessions::table.find(session_id))
                    .set((
                        auth_sessions::revision.eq(new_revision),
                        auth_sessions::revoked_at.eq(Some(now)),
                        auth_sessions::ciphertext.eq(ciphertext),
                        auth_sessions::updated_at.eq(diesel::dsl::now),
                    ))
                    .execute(conn)?;

                delete_host_relay_leases_if_no_other_active_grant(
                    conn,
                    user_id,
                    project_id,
                    deployment,
                    enclave_key,
                    session_id,
                    expected_host_public_key,
                    now,
                )?;
                return Ok(ManagedHostRefreshOutcome::ReuseDetectedRevoked);
            }

            let absolute = record
                .absolute_expires_at
                .ok_or(DBError::InvalidSessionState)?;
            let next_inactivity = now
                .saturating_add(MANAGED_HOST_INACTIVITY_SECS)
                .min(absolute);
            if is_normal_rotation {
                record.previous_refresh_jti = Some(record.active_refresh_jti);
                record.previous_refresh_grace_until =
                    Some(now.saturating_add(MANAGED_HOST_REFRESH_GRACE_SECS));
            } else {
                // Single-step crash-recovery grace retry consumed: clear grace
                // fields so any further replay triggers RFC 9700 revocation.
                record.previous_refresh_jti = None;
                record.previous_refresh_grace_until = None;
            }
            record.active_refresh_jti = new_refresh_jti;
            record.last_refreshed_at = now;
            record.inactivity_expires_at = next_inactivity;
            record.revision = record
                .revision
                .checked_add(1)
                .ok_or(DBError::InvalidSessionState)?;
            let new_revision =
                i64::try_from(record.revision).map_err(|_| DBError::InvalidSessionState)?;
            let ciphertext = binding
                .seal(enclave_key, &record)
                .map_err(DBError::EncryptionError)?;

            diesel::update(auth_sessions::table.find(session_id))
                .set((
                    auth_sessions::revision.eq(new_revision),
                    auth_sessions::active_refresh_jti.eq(record.active_refresh_jti),
                    auth_sessions::expires_at.eq(record.effective_expiry()),
                    auth_sessions::ciphertext.eq(ciphertext),
                    auth_sessions::updated_at.eq(diesel::dsl::now),
                ))
                .execute(conn)?;

            Ok(ManagedHostRefreshOutcome::Rotated(Box::new(record)))
        })
    }

    /// Revokes one session durably. Idempotent if already revoked (without
    /// touching `remote_enrollment_records`). When transitioning a
    /// `managed_work_host` from unrevoked → revoked, deletes relay leases only
    /// if no other active grant exists for `(user_id, host_public_key)`.
    #[allow(clippy::too_many_arguments)]
    pub fn revoke_atomic(
        conn: &mut PgConnection,
        session_id: Uuid,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        expected_category: SessionCategory,
        reason: RevocationReason,
        now: i64,
    ) -> Result<RevokeSessionOutcome, DBError> {
        conn.transaction(|conn| {
            users::table
                .filter(users::uuid.eq(user_id))
                .select(users::id)
                .for_update()
                .first::<i32>(conn)?;

            let Some(row) = auth_sessions::table
                .find(session_id)
                .for_update()
                .first::<Self>(conn)
                .optional()?
            else {
                return Ok(RevokeSessionOutcome::NotFound);
            };
            if row.user_id != user_id
                || row.project_id != project_id
                || row.category != expected_category.as_str()
            {
                return Ok(RevokeSessionOutcome::NotFound);
            }
            let binding = SessionBinding {
                session_id,
                user_id,
                project_id,
                deployment,
                category: expected_category,
            };
            let mut record = binding
                .open(enclave_key, &row.ciphertext)
                .map_err(|_| DBError::InvalidSessionState)?;
            if let Some(existing_revoked_at) = record.revoked_at {
                return Ok(RevokeSessionOutcome::AlreadyRevoked(existing_revoked_at));
            }

            record.revoked_at = Some(now);
            record.revocation_reason = Some(reason);
            record.previous_refresh_jti = None;
            record.previous_refresh_grace_until = None;
            record.revision = record
                .revision
                .checked_add(1)
                .ok_or(DBError::InvalidSessionState)?;
            let new_revision =
                i64::try_from(record.revision).map_err(|_| DBError::InvalidSessionState)?;
            let ciphertext = binding
                .seal(enclave_key, &record)
                .map_err(DBError::EncryptionError)?;

            diesel::update(auth_sessions::table.find(session_id))
                .set((
                    auth_sessions::revision.eq(new_revision),
                    auth_sessions::revoked_at.eq(Some(now)),
                    auth_sessions::ciphertext.eq(ciphertext),
                    auth_sessions::updated_at.eq(diesel::dsl::now),
                ))
                .execute(conn)?;

            if expected_category == SessionCategory::ManagedWorkHost {
                if let Some(ref host_public_key) = record.host_public_key {
                    delete_host_relay_leases_if_no_other_active_grant(
                        conn,
                        user_id,
                        project_id,
                        deployment,
                        enclave_key,
                        session_id,
                        host_public_key,
                        now,
                    )?;
                }
            }

            Ok(RevokeSessionOutcome::Revoked(now))
        })
    }

    /// Revokes one session owned by `(user_id, project_id)` across either
    /// `user` or `managed_work_host` category. Idempotent when already revoked.
    #[allow(clippy::too_many_arguments)]
    pub fn revoke_any_category_atomic(
        conn: &mut PgConnection,
        session_id: Uuid,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        now: i64,
    ) -> Result<RevokeAnySessionOutcome, DBError> {
        conn.transaction(|conn| {
            users::table
                .filter(users::uuid.eq(user_id))
                .select(users::id)
                .for_update()
                .first::<i32>(conn)?;

            let Some(row) = auth_sessions::table
                .find(session_id)
                .for_update()
                .first::<Self>(conn)
                .optional()?
            else {
                return Ok(RevokeAnySessionOutcome::NotFound);
            };
            if row.user_id != user_id || row.project_id != project_id {
                return Ok(RevokeAnySessionOutcome::NotFound);
            }
            let Some(category) = SessionCategory::from_str_strict(&row.category) else {
                return Ok(RevokeAnySessionOutcome::NotFound);
            };

            let binding = SessionBinding {
                session_id,
                user_id,
                project_id,
                deployment,
                category,
            };
            let mut record = binding
                .open(enclave_key, &row.ciphertext)
                .map_err(|_| DBError::InvalidSessionState)?;
            if let Some(existing_revoked_at) = record.revoked_at {
                return Ok(RevokeAnySessionOutcome::AlreadyRevoked {
                    category,
                    revoked_at: existing_revoked_at,
                });
            }

            let reason = match category {
                SessionCategory::User => RevocationReason::UserRevokedSession,
                SessionCategory::ManagedWorkHost => RevocationReason::UserRevokedHost,
            };
            record.revoked_at = Some(now);
            record.revocation_reason = Some(reason);
            record.previous_refresh_jti = None;
            record.previous_refresh_grace_until = None;
            record.revision = record
                .revision
                .checked_add(1)
                .ok_or(DBError::InvalidSessionState)?;
            let new_revision =
                i64::try_from(record.revision).map_err(|_| DBError::InvalidSessionState)?;
            let ciphertext = binding
                .seal(enclave_key, &record)
                .map_err(DBError::EncryptionError)?;

            diesel::update(auth_sessions::table.find(session_id))
                .set((
                    auth_sessions::revision.eq(new_revision),
                    auth_sessions::revoked_at.eq(Some(now)),
                    auth_sessions::ciphertext.eq(ciphertext),
                    auth_sessions::updated_at.eq(diesel::dsl::now),
                ))
                .execute(conn)?;

            if category == SessionCategory::ManagedWorkHost {
                if let Some(ref host_public_key) = record.host_public_key {
                    delete_host_relay_leases_if_no_other_active_grant(
                        conn,
                        user_id,
                        project_id,
                        deployment,
                        enclave_key,
                        session_id,
                        host_public_key,
                        now,
                    )?;
                }
            }

            Ok(RevokeAnySessionOutcome::Revoked {
                category,
                revoked_at: now,
            })
        })
    }

    /// Atomically revokes all active `user` sessions except `preserve_session_id`,
    /// and when `include_managed_hosts` is `true`, also revokes all active
    /// `managed_work_host` sessions and, when no active managed-host grant
    /// remains for `(user_id, project_id)` (or an unreadable managed-host row
    /// was deleted), removes all of the user's device/window/admission relay
    /// records. Unreadable in-scope rows are deleted in the same transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn revoke_other_sessions_atomic(
        conn: &mut PgConnection,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        preserve_session_id: Option<Uuid>,
        include_managed_hosts: bool,
        now: i64,
    ) -> Result<RevokeOtherSessionsOutcome, DBError> {
        conn.transaction(|conn| {
            users::table
                .filter(users::uuid.eq(user_id))
                .select(users::id)
                .for_update()
                .first::<i32>(conn)?;

            User::bump_legacy_tokens_revoked_before_in_tx(conn, user_id, now)?;

            let rows: Vec<Self> = if include_managed_hosts {
                auth_sessions::table
                    .filter(auth_sessions::user_id.eq(user_id))
                    .for_update()
                    .load::<Self>(conn)?
            } else {
                auth_sessions::table
                    .filter(auth_sessions::user_id.eq(user_id))
                    .filter(auth_sessions::category.eq(SessionCategory::User.as_str()))
                    .for_update()
                    .load::<Self>(conn)?
            };

            let mut revoked_user_count = 0u64;
            let mut revoked_managed_host_count = 0u64;
            let mut unreadable_deleted = 0u64;
            let mut unreadable_managed_host_deleted = false;

            for row in rows {
                if preserve_session_id == Some(row.session_id) || row.project_id != project_id {
                    continue;
                }
                let Some(category) = SessionCategory::from_str_strict(&row.category) else {
                    continue;
                };
                if category == SessionCategory::ManagedWorkHost && !include_managed_hosts {
                    continue;
                }

                let binding = SessionBinding {
                    session_id: row.session_id,
                    user_id,
                    project_id,
                    deployment,
                    category,
                };
                let Ok(mut record) = binding.open(enclave_key, &row.ciphertext) else {
                    diesel::delete(auth_sessions::table.find(row.session_id)).execute(conn)?;
                    unreadable_deleted += 1;
                    if category == SessionCategory::ManagedWorkHost {
                        unreadable_managed_host_deleted = true;
                    }
                    continue;
                };
                if !record.is_active(now) {
                    continue;
                }

                let reason = match category {
                    SessionCategory::User => RevocationReason::UserRevokedSession,
                    SessionCategory::ManagedWorkHost => RevocationReason::UserRevokedHost,
                };
                record.revoked_at = Some(now);
                record.revocation_reason = Some(reason);
                record.revision = record
                    .revision
                    .checked_add(1)
                    .ok_or(DBError::InvalidSessionState)?;
                let new_revision =
                    i64::try_from(record.revision).map_err(|_| DBError::InvalidSessionState)?;
                let ciphertext = binding
                    .seal(enclave_key, &record)
                    .map_err(DBError::EncryptionError)?;

                diesel::update(auth_sessions::table.find(row.session_id))
                    .set((
                        auth_sessions::revision.eq(new_revision),
                        auth_sessions::revoked_at.eq(Some(now)),
                        auth_sessions::ciphertext.eq(ciphertext),
                        auth_sessions::updated_at.eq(diesel::dsl::now),
                    ))
                    .execute(conn)?;

                match category {
                    SessionCategory::User => revoked_user_count += 1,
                    SessionCategory::ManagedWorkHost => {
                        revoked_managed_host_count += 1;
                    }
                }
            }
            crate::unreadable_sessions::record_unreadable_deleted(unreadable_deleted);

            if include_managed_hosts
                && (unreadable_managed_host_deleted
                    || !has_active_managed_host_grant_in_tx(
                        conn,
                        user_id,
                        project_id,
                        deployment,
                        enclave_key,
                        now,
                    )?)
            {
                wipe_remote_enrollment_records_in_tx(conn, user_id)?;
            }

            Ok(RevokeOtherSessionsOutcome {
                revoked_count: revoked_user_count + revoked_managed_host_count,
                revoked_user_count,
                revoked_managed_host_count,
                revoked_at: now,
            })
        })
    }

    /// Locks the caller's durable `user` session row `FOR UPDATE`, opens its
    /// AEAD record, and verifies that it belongs to `(user_id, project_id)` and
    /// is still active at `now`.
    ///
    /// Callers must already hold `users FOR UPDATE` for `user_id` inside the
    /// active transaction so all multi-table mutations preserve the
    /// `users -> auth_sessions` lock hierarchy.
    #[allow(clippy::too_many_arguments)]
    pub fn verify_active_caller_user_session_in_tx(
        conn: &mut PgConnection,
        caller_session_id: Uuid,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        now: i64,
    ) -> Result<VerifiedCallerUserSession, DBError> {
        let caller_row = auth_sessions::table
            .find(caller_session_id)
            .for_update()
            .first::<Self>(conn)
            .optional()?
            .ok_or(DBError::InvalidSessionState)?;
        if caller_row.user_id != user_id
            || caller_row.project_id != project_id
            || caller_row.category != SessionCategory::User.as_str()
        {
            return Err(DBError::InvalidSessionState);
        }
        let binding = SessionBinding {
            session_id: caller_session_id,
            user_id,
            project_id,
            deployment,
            category: SessionCategory::User,
        };
        let record = binding
            .open(enclave_key, &caller_row.ciphertext)
            .map_err(|_| DBError::InvalidSessionState)?;
        if !record.is_active(now) {
            return Err(DBError::InvalidSessionState);
        }
        Ok(VerifiedCallerUserSession {
            session_id: caller_session_id,
            user_id,
            project_id,
        })
    }

    /// Revokes all active `user`-category sessions for `user_id` whose
    /// AEAD-authenticated `AuthSessionRecord.passkey_credential_lookup_hash`
    /// matches `passkey_lookup_hash` with `RevocationReason::PasskeyRemoved`.
    /// Leaves other passkeys' `user` sessions and all `managed_work_host`
    /// sessions untouched. Returns the revoked session IDs. Caller must hold
    /// the `users` row lock inside an open transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn revoke_user_sessions_for_passkey_in_tx(
        conn: &mut PgConnection,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        passkey_lookup_hash: &[u8; 32],
        now: i64,
    ) -> Result<Vec<Uuid>, DBError> {
        Self::revoke_matching_user_sessions_in_tx(
            conn,
            user_id,
            project_id,
            deployment,
            enclave_key,
            UserSessionRevocationScope::MatchingPasskeyLookupHash(hex::encode(passkey_lookup_hash)),
            RevocationReason::PasskeyRemoved,
            now,
        )
    }

    /// Revokes all active `user`-category sessions for `user_id` with `reason`,
    /// leaving `managed_work_host` sessions untouched. Returns the revoked
    /// session IDs. Caller must hold the `users` row lock inside an open
    /// transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn revoke_all_user_sessions_with_reason_in_tx(
        conn: &mut PgConnection,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        reason: RevocationReason,
        now: i64,
    ) -> Result<Vec<Uuid>, DBError> {
        Self::revoke_matching_user_sessions_in_tx(
            conn,
            user_id,
            project_id,
            deployment,
            enclave_key,
            UserSessionRevocationScope::AllActive,
            reason,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn revoke_matching_user_sessions_in_tx(
        conn: &mut PgConnection,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        scope: UserSessionRevocationScope,
        reason: RevocationReason,
        now: i64,
    ) -> Result<Vec<Uuid>, DBError> {
        let rows = auth_sessions::table
            .filter(auth_sessions::user_id.eq(user_id))
            .filter(auth_sessions::category.eq(SessionCategory::User.as_str()))
            .for_update()
            .load::<Self>(conn)?;

        let mut revoked = Vec::new();
        let mut unreadable_deleted = 0u64;
        for row in rows {
            if row.project_id != project_id {
                continue;
            }
            let binding = SessionBinding {
                session_id: row.session_id,
                user_id,
                project_id,
                deployment,
                category: SessionCategory::User,
            };
            let Ok(mut record) = binding.open(enclave_key, &row.ciphertext) else {
                diesel::delete(auth_sessions::table.find(row.session_id)).execute(conn)?;
                unreadable_deleted += 1;
                continue;
            };
            if !record.is_active(now) {
                continue;
            }
            let matches_scope = match &scope {
                UserSessionRevocationScope::MatchingPasskeyLookupHash(target_hash_hex) => {
                    record.passkey_credential_lookup_hash.as_deref()
                        == Some(target_hash_hex.as_str())
                }
                UserSessionRevocationScope::AllActive => true,
            };
            if !matches_scope {
                continue;
            }

            record.revoked_at = Some(now);
            record.revocation_reason = Some(reason);
            record.previous_refresh_jti = None;
            record.previous_refresh_grace_until = None;
            record.revision = record
                .revision
                .checked_add(1)
                .ok_or(DBError::InvalidSessionState)?;
            let new_revision =
                i64::try_from(record.revision).map_err(|_| DBError::InvalidSessionState)?;
            let ciphertext = binding
                .seal(enclave_key, &record)
                .map_err(DBError::EncryptionError)?;

            diesel::update(auth_sessions::table.find(row.session_id))
                .set((
                    auth_sessions::revision.eq(new_revision),
                    auth_sessions::revoked_at.eq(Some(now)),
                    auth_sessions::ciphertext.eq(ciphertext),
                    auth_sessions::updated_at.eq(diesel::dsl::now),
                ))
                .execute(conn)?;
            revoked.push(row.session_id);
        }
        crate::unreadable_sessions::record_unreadable_deleted(unreadable_deleted);
        Ok(revoked)
    }

    /// Marks all active `user` and `managed_work_host` sessions for `user_id`
    /// revoked with `reason` (preserving 90-day audit history), bumps
    /// `users.legacy_tokens_revoked_before`, deletes unreadable in-scope rows,
    /// and — whenever an unreadable managed-host row was deleted or no active
    /// managed-host grant remains for `(user_id, project_id)` — deletes every
    /// device/window/admission relay record for the user. Caller must hold the
    /// `users` row lock inside an open transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn revoke_all_active_sessions_with_reason_in_tx(
        conn: &mut PgConnection,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        reason: RevocationReason,
        now: i64,
    ) -> Result<(), DBError> {
        User::bump_legacy_tokens_revoked_before_in_tx(conn, user_id, now)?;

        let rows = auth_sessions::table
            .filter(auth_sessions::user_id.eq(user_id))
            .for_update()
            .load::<Self>(conn)?;
        let mut unreadable_deleted = 0u64;
        let mut unreadable_managed_host_deleted = false;

        for row in rows {
            if row.project_id != project_id {
                continue;
            }
            let Some(category) = SessionCategory::from_str_strict(&row.category) else {
                continue;
            };
            let binding = SessionBinding {
                session_id: row.session_id,
                user_id,
                project_id,
                deployment,
                category,
            };
            let Ok(mut record) = binding.open(enclave_key, &row.ciphertext) else {
                diesel::delete(auth_sessions::table.find(row.session_id)).execute(conn)?;
                unreadable_deleted += 1;
                if category == SessionCategory::ManagedWorkHost {
                    unreadable_managed_host_deleted = true;
                }
                continue;
            };
            if !record.is_active(now) {
                continue;
            }
            record.revoked_at = Some(now);
            record.revocation_reason = Some(reason);
            record.previous_refresh_jti = None;
            record.previous_refresh_grace_until = None;
            record.revision = record
                .revision
                .checked_add(1)
                .ok_or(DBError::InvalidSessionState)?;
            let new_revision =
                i64::try_from(record.revision).map_err(|_| DBError::InvalidSessionState)?;
            let ciphertext = binding
                .seal(enclave_key, &record)
                .map_err(DBError::EncryptionError)?;

            diesel::update(auth_sessions::table.find(row.session_id))
                .set((
                    auth_sessions::revision.eq(new_revision),
                    auth_sessions::revoked_at.eq(Some(now)),
                    auth_sessions::ciphertext.eq(ciphertext),
                    auth_sessions::updated_at.eq(diesel::dsl::now),
                ))
                .execute(conn)?;
        }

        crate::unreadable_sessions::record_unreadable_deleted(unreadable_deleted);

        if unreadable_managed_host_deleted
            || !has_active_managed_host_grant_in_tx(
                conn,
                user_id,
                project_id,
                deployment,
                enclave_key,
                now,
            )?
        {
            wipe_remote_enrollment_records_in_tx(conn, user_id)?;
        }

        Ok(())
    }

    /// Called atomically inside password-change and password-reset
    /// transactions. Always advances `users.legacy_tokens_revoked_before` so
    /// legacy stateless tokens (including OAuth-backed ones) are rejected.
    ///
    /// On non-destructive password change / preserving reset, marks active
    /// `auth_sessions` revoked with `RevocationReason::PasswordChanged`
    /// (preserving 90-day audit history); unreadable in-scope rows are deleted
    /// and, when no active managed-host grant remains for the project (or an
    /// unreadable managed-host row was deleted), all of the user's
    /// device/window/admission relay records are deleted too. On destructive
    /// reset, deletes all `auth_sessions` and all `remote_enrollment_records`
    /// for the user.
    pub fn revoke_all_for_user_in_tx(
        conn: &mut PgConnection,
        user_id: Uuid,
        mode: PasswordResetRevocationMode<'_>,
        now: i64,
    ) -> Result<(), DBError> {
        match mode {
            PasswordResetRevocationMode::Destructive {
                deployment,
                enclave_key,
            } => {
                User::bump_legacy_tokens_revoked_before_in_tx(conn, user_id, now)?;
                let rows = auth_sessions::table
                    .filter(auth_sessions::user_id.eq(user_id))
                    .for_update()
                    .load::<Self>(conn)?;
                let unreadable =
                    count_unreadable_rows_in_tx(&rows, user_id, deployment, enclave_key);
                diesel::delete(auth_sessions::table.filter(auth_sessions::user_id.eq(user_id)))
                    .execute(conn)?;
                diesel::delete(
                    remote_enrollment_records::table
                        .filter(remote_enrollment_records::user_id.eq(user_id)),
                )
                .execute(conn)?;
                crate::unreadable_sessions::record_unreadable_deleted(unreadable);
                Ok(())
            }
            PasswordResetRevocationMode::PreserveAudit {
                project_id,
                deployment,
                enclave_key,
            } => Self::revoke_all_active_sessions_with_reason_in_tx(
                conn,
                user_id,
                project_id,
                deployment,
                enclave_key,
                RevocationReason::PasswordChanged,
                now,
            ),
        }
    }
}
