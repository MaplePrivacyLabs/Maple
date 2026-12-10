use chrono::{DateTime, Utc};
use diesel::prelude::*;
use uuid::Uuid;

use crate::{
    auth_sessions::{
        AuthSessionRecord, RevocationReason, SessionBinding, SessionCategory,
        MANAGED_HOST_INACTIVITY_SECS, MAX_ACTIVE_SESSIONS_PER_CATEGORY,
        STALE_SESSION_RETENTION_SECS,
    },
    db::DBError,
    models::schema::{auth_sessions, remote_enrollment_records, users},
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevokeOtherSessionsOutcome {
    pub revoked_count: u64,
    pub revoked_user_count: u64,
    pub revoked_managed_host_count: u64,
    pub revoked_at: i64,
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

fn prune_and_enforce_capacity(
    conn: &mut PgConnection,
    user_id: Uuid,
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
                // Ordinary user sessions have no list/revoke management UI and
                // OAuth-only users cannot password-reset, so LRU-evict the
                // oldest active user rows rather than locking the account out.
                let to_evict = active_count - (MAX_ACTIVE_SESSIONS_PER_CATEGORY - 1);
                let victim_ids: Vec<Uuid> = auth_sessions::table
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
                    .select(auth_sessions::session_id)
                    .load::<Uuid>(conn)?;
                if !victim_ids.is_empty() {
                    diesel::delete(
                        auth_sessions::table.filter(auth_sessions::session_id.eq_any(victim_ids)),
                    )
                    .execute(conn)?;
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

impl AuthSessionRow {
    pub fn get(conn: &mut PgConnection, session_id: Uuid) -> Result<Option<Self>, DBError> {
        auth_sessions::table
            .find(session_id)
            .first(conn)
            .optional()
            .map_err(Into::into)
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

    pub fn insert_user_session(
        conn: &mut PgConnection,
        row: &NewAuthSessionRow,
        now: i64,
    ) -> Result<Self, DBError> {
        conn.transaction(|conn| {
            users::table
                .filter(users::uuid.eq(row.user_id))
                .select(users::id)
                .for_update()
                .first::<i32>(conn)?;
            prune_and_enforce_capacity(conn, row.user_id, SessionCategory::User, now)?;
            diesel::insert_into(auth_sessions::table)
                .values(row)
                .get_result(conn)
                .map_err(map_insert_error)
        })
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

            prune_and_enforce_capacity(conn, user_id, SessionCategory::ManagedWorkHost, now)?;
            diesel::insert_into(auth_sessions::table)
                .values(new_row)
                .get_result(conn)
                .map_err(map_insert_error)
        })
    }

    /// Refreshes an ordinary durable `user` session without revoking on
    /// concurrent multi-tab refresh races.
    #[allow(clippy::too_many_arguments)]
    pub fn refresh_user_session_atomic(
        conn: &mut PgConnection,
        session_id: Uuid,
        user_id: Uuid,
        project_id: i32,
        deployment: &str,
        enclave_key: &[u8],
        new_refresh_jti: Uuid,
        refresh_ttl_secs: i64,
        now: i64,
    ) -> Result<AuthSessionRecord, DBError> {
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

            Ok(record)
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

            if presented_refresh_jti != record.active_refresh_jti {
                record.revoked_at = Some(now);
                record.revocation_reason = Some(RevocationReason::RefreshReuseDetected);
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
    /// `managed_work_host` sessions and removes their relay leases.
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

            let rows: Vec<Self> = if include_managed_hosts {
                auth_sessions::table
                    .filter(auth_sessions::user_id.eq(user_id))
                    .filter(auth_sessions::revoked_at.is_null())
                    .for_update()
                    .load::<Self>(conn)?
            } else {
                auth_sessions::table
                    .filter(auth_sessions::user_id.eq(user_id))
                    .filter(auth_sessions::category.eq(SessionCategory::User.as_str()))
                    .filter(auth_sessions::revoked_at.is_null())
                    .for_update()
                    .load::<Self>(conn)?
            };

            let mut revoked_user_count = 0u64;
            let mut revoked_managed_host_count = 0u64;
            let mut revoked_hosts: Vec<(Uuid, String)> = Vec::new();
            let mut seen_host_keys = std::collections::HashSet::new();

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
                        if let Some(host_public_key) = record.host_public_key {
                            if seen_host_keys.insert(host_public_key.clone()) {
                                revoked_hosts.push((row.session_id, host_public_key));
                            }
                        }
                    }
                }
            }

            for (revoked_sid, host_public_key) in revoked_hosts {
                delete_host_relay_leases_if_no_other_active_grant(
                    conn,
                    user_id,
                    project_id,
                    deployment,
                    enclave_key,
                    revoked_sid,
                    &host_public_key,
                    now,
                )?;
            }

            Ok(RevokeOtherSessionsOutcome {
                revoked_count: revoked_user_count + revoked_managed_host_count,
                revoked_user_count,
                revoked_managed_host_count,
                revoked_at: now,
            })
        })
    }

    /// Called atomically inside password-change and password-reset
    /// transactions. Deletes every durable session (user + managed host) so all
    /// prior tokens fail closed immediately, and removes relay enrollment
    /// records for revoked managed hosts (or all remote enrollment rows on
    /// destructive reset).
    pub fn revoke_all_for_user_in_tx(
        conn: &mut PgConnection,
        user_id: Uuid,
        delete_all_remote_records: bool,
    ) -> Result<(), DBError> {
        let host_keys: Vec<String> = auth_sessions::table
            .filter(auth_sessions::user_id.eq(user_id))
            .filter(auth_sessions::host_public_key.is_not_null())
            .select(auth_sessions::host_public_key)
            .load::<Option<String>>(conn)?
            .into_iter()
            .flatten()
            .collect();

        diesel::delete(auth_sessions::table.filter(auth_sessions::user_id.eq(user_id)))
            .execute(conn)?;

        if delete_all_remote_records {
            diesel::delete(
                remote_enrollment_records::table
                    .filter(remote_enrollment_records::user_id.eq(user_id)),
            )
            .execute(conn)?;
        } else if !host_keys.is_empty() {
            diesel::delete(
                remote_enrollment_records::table
                    .filter(remote_enrollment_records::user_id.eq(user_id))
                    .filter(remote_enrollment_records::kind.eq_any(["device", "window"]))
                    .filter(remote_enrollment_records::record_id.eq_any(&host_keys)),
            )
            .execute(conn)?;
            diesel::delete(
                remote_enrollment_records::table
                    .filter(remote_enrollment_records::user_id.eq(user_id))
                    .filter(remote_enrollment_records::kind.eq("admission")),
            )
            .execute(conn)?;
        }

        Ok(())
    }
}
