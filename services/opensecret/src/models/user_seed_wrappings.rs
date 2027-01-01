use crate::models::octet_length;
use crate::models::schema::user_seed_wrappings;
use crate::models::user_passkeys::MAX_PASSKEYS_PER_USER;
use crate::seed_wrapping::{
    CredentialKind, MAX_RECOVERY_ENVELOPE_BYTES, MIN_RECOVERY_ENVELOPE_BYTES,
};
use chrono::{DateTime, Utc};
use diesel::dsl::case_when;
use diesel::prelude::*;
use diesel::upsert::excluded;
use thiserror::Error;
use uuid::Uuid;

#[derive(Error, Debug)]
pub enum UserSeedWrappingError {
    #[error("Database error: {0}")]
    DatabaseError(#[from] diesel::result::Error),
    #[error("Invalid stored recovery wrapping")]
    InvalidRecoveryWrapping,
    #[error("Stored seed wrapping rows violate storage bounds")]
    StorageIntegrity,
}

/// Columns of a seed wrap with oversized `credential_lookup_hash` and
/// `seed_enc` replaced by NULL, so PostgreSQL never transfers an oversized
/// value. Every credential kind wraps a BIP-39 mnemonic, so the recovery
/// envelope bounds cover all kinds. Used by every reader that returns full
/// wrap rows.
macro_rules! bounded_wrapping_columns {
    () => {
        (
            user_seed_wrappings::id,
            user_seed_wrappings::user_id,
            user_seed_wrappings::credential_kind,
            case_when(
                octet_length(user_seed_wrappings::credential_lookup_hash).eq(32),
                user_seed_wrappings::credential_lookup_hash,
            ),
            user_seed_wrappings::wrapping_version,
            case_when(
                octet_length(user_seed_wrappings::seed_enc).between(
                    MIN_RECOVERY_ENVELOPE_BYTES as i32,
                    MAX_RECOVERY_ENVELOPE_BYTES as i32,
                ),
                user_seed_wrappings::seed_enc,
            ),
            user_seed_wrappings::created_at,
            user_seed_wrappings::updated_at,
            user_seed_wrappings::recovery_last_used_at,
            user_seed_wrappings::recovery_use_count,
        )
    };
}

/// SQL returns NULL for invalid-sized fields instead of transferring their
/// contents. This projection must be validated before it becomes a seed wrap.
#[derive(Queryable)]
struct StoredWrappingRow {
    id: i64,
    user_id: Uuid,
    credential_kind: String,
    credential_lookup_hash: Option<Vec<u8>>,
    wrapping_version: i16,
    seed_enc: Option<Vec<u8>>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    recovery_last_used_at: Option<DateTime<Utc>>,
    recovery_use_count: i32,
}

impl StoredWrappingRow {
    /// Validates the SQL-side bounds again in Rust. `None` means the row
    /// failed a storage bound; the caller decides which error that is.
    fn into_validated(self) -> Option<UserSeedWrapping> {
        let credential_lookup_hash = self
            .credential_lookup_hash
            .filter(|hash| hash.len() == 32)?;
        let seed_enc = self.seed_enc.filter(|seed| {
            (MIN_RECOVERY_ENVELOPE_BYTES..=MAX_RECOVERY_ENVELOPE_BYTES).contains(&seed.len())
        })?;
        Some(UserSeedWrapping {
            id: self.id,
            user_id: self.user_id,
            credential_kind: self.credential_kind,
            credential_lookup_hash,
            wrapping_version: self.wrapping_version,
            seed_enc,
            created_at: self.created_at,
            updated_at: self.updated_at,
            recovery_last_used_at: self.recovery_last_used_at,
            recovery_use_count: self.recovery_use_count,
        })
    }
}

/// A wrap's decryption candidate: the unwrapping loop needs only the
/// envelope and its version. The lookup hash is deliberately absent — it is
/// lookup metadata the loop never reads, so a corrupt hash cannot disqualify
/// an otherwise healthy envelope, and an oversized hash value is never
/// materialized at all.
pub struct SeedWrapCandidate {
    pub wrapping_version: i16,
    pub seed_enc: Vec<u8>,
}

/// SQL returns NULL for an out-of-bounds envelope instead of transferring
/// its contents.
#[derive(Queryable)]
struct StoredCandidateRow {
    wrapping_version: i16,
    seed_enc: Option<Vec<u8>>,
}

impl StoredCandidateRow {
    fn into_validated(self) -> Option<SeedWrapCandidate> {
        let seed_enc = self.seed_enc.filter(|seed| {
            (MIN_RECOVERY_ENVELOPE_BYTES..=MAX_RECOVERY_ENVELOPE_BYTES).contains(&seed.len())
        })?;
        Some(SeedWrapCandidate {
            wrapping_version: self.wrapping_version,
            seed_enc,
        })
    }
}

/// Lists the envelopes a credential kind could still unwrap. The projection
/// keeps an oversized `seed_enc` out of memory (such a wrap can never decrypt
/// and is excluded) and the cap fails closed on overflow instead of silently
/// truncating.
pub fn get_candidates_for_user_and_kind(
    conn: &mut PgConnection,
    lookup_user_id: Uuid,
    lookup_credential_kind: &str,
) -> Result<Vec<SeedWrapCandidate>, UserSeedWrappingError> {
    let rows = user_seed_wrappings::table
        .filter(user_seed_wrappings::user_id.eq(lookup_user_id))
        .filter(user_seed_wrappings::credential_kind.eq(lookup_credential_kind))
        .select((
            user_seed_wrappings::wrapping_version,
            case_when(
                octet_length(user_seed_wrappings::seed_enc).between(
                    MIN_RECOVERY_ENVELOPE_BYTES as i32,
                    MAX_RECOVERY_ENVELOPE_BYTES as i32,
                ),
                user_seed_wrappings::seed_enc,
            ),
        ))
        .order(user_seed_wrappings::id.asc())
        .limit(MAX_PASSKEYS_PER_USER + 1)
        .load::<StoredCandidateRow>(conn)?;
    if rows.len() > MAX_PASSKEYS_PER_USER as usize {
        return Err(UserSeedWrappingError::StorageIntegrity);
    }
    Ok(rows
        .into_iter()
        .filter_map(StoredCandidateRow::into_validated)
        .collect())
}

#[derive(Queryable, Identifiable, Clone, Debug)]
#[diesel(table_name = user_seed_wrappings)]
pub struct UserSeedWrapping {
    pub id: i64,
    pub user_id: Uuid,
    pub credential_kind: String,
    pub credential_lookup_hash: Vec<u8>,
    pub wrapping_version: i16,
    pub seed_enc: Vec<u8>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Last successful preserving reset that opened this wrap. `None` until the
    /// code is first used. A rotation replaces the row, so the count restarts.
    pub recovery_last_used_at: Option<DateTime<Utc>>,
    /// Successful preserving resets that opened this wrap.
    pub recovery_use_count: i32,
}

/// A seed wrap reduced to the columns the passkey bijection check compares:
/// its lookup hash and wrapping version. Loading references never reads
/// `seed_enc`, so integrity checks never pull ciphertext into memory.
#[derive(Clone, Debug)]
pub struct SeedWrapReference {
    pub credential_lookup_hash: Vec<u8>,
    pub wrapping_version: i16,
}

/// The bijection columns as PostgreSQL returns them: an oversized lookup
/// hash becomes NULL instead of being transferred.
#[derive(Queryable)]
struct StoredWrapReferenceRow {
    credential_lookup_hash: Option<Vec<u8>>,
    wrapping_version: i16,
}

impl StoredWrapReferenceRow {
    fn into_validated(self) -> Option<SeedWrapReference> {
        let credential_lookup_hash = self
            .credential_lookup_hash
            .filter(|hash| hash.len() == 32)?;
        Some(SeedWrapReference {
            credential_lookup_hash,
            wrapping_version: self.wrapping_version,
        })
    }
}

impl UserSeedWrapping {
    /// Lists the full wrap rows of one credential kind. Test and maintenance
    /// inspection only: unwrapping goes through [`get_candidates_for_user_and_kind`]
    /// and existence decisions go through [`Self::count_for_user_and_kind`].
    /// Rows whose lookup hash or envelope violates the storage bounds are
    /// excluded (the SQL projection never transfers the oversized bytes),
    /// and the cap fails closed on overflow instead of silently truncating.
    pub fn get_for_user_and_kind(
        conn: &mut PgConnection,
        lookup_user_id: Uuid,
        lookup_credential_kind: &str,
    ) -> Result<Vec<Self>, UserSeedWrappingError> {
        let rows = user_seed_wrappings::table
            .filter(user_seed_wrappings::user_id.eq(lookup_user_id))
            .filter(user_seed_wrappings::credential_kind.eq(lookup_credential_kind))
            .select(bounded_wrapping_columns!())
            .order(user_seed_wrappings::id.asc())
            .limit(MAX_PASSKEYS_PER_USER + 1)
            .load::<StoredWrappingRow>(conn)?;
        if rows.len() > MAX_PASSKEYS_PER_USER as usize {
            return Err(UserSeedWrappingError::StorageIntegrity);
        }
        Ok(rows
            .into_iter()
            .filter_map(StoredWrappingRow::into_validated)
            .collect())
    }

    /// Recovery has a single active slot. Bound both binary fields in the same
    /// query snapshot, and reject invalid sizes or duplicate slots as storage
    /// integrity failures, not as an absent wrap or a wrong recovery code.
    pub fn get_recovery_for_user(
        conn: &mut PgConnection,
        lookup_user_id: Uuid,
    ) -> Result<Option<Self>, UserSeedWrappingError> {
        use user_seed_wrappings as w;

        let mut rows = w::table
            .filter(w::user_id.eq(lookup_user_id))
            .filter(w::credential_kind.eq(CredentialKind::Recovery.as_str()))
            .select(bounded_wrapping_columns!())
            .limit(2)
            .load::<StoredWrappingRow>(conn)?;
        if rows.len() > 1 {
            return Err(UserSeedWrappingError::InvalidRecoveryWrapping);
        }
        let Some(row) = rows.pop() else {
            return Ok(None);
        };
        row.into_validated()
            .ok_or(UserSeedWrappingError::InvalidRecoveryWrapping)
            .map(Some)
    }

    /// Loads the single wrap matching a credential. The unique index on
    /// `(user_id, credential_kind, credential_lookup_hash, wrapping_version)`
    /// bounds the result to one row; the projection keeps oversized values
    /// out of memory.
    pub fn get_by_credential(
        conn: &mut PgConnection,
        lookup_user_id: Uuid,
        lookup_credential_kind: &str,
        lookup_credential_hash: &[u8],
        lookup_wrapping_version: i16,
    ) -> Result<Option<Self>, UserSeedWrappingError> {
        let Some(row) = user_seed_wrappings::table
            .filter(user_seed_wrappings::user_id.eq(lookup_user_id))
            .filter(user_seed_wrappings::credential_kind.eq(lookup_credential_kind))
            .filter(user_seed_wrappings::credential_lookup_hash.eq(lookup_credential_hash))
            .filter(user_seed_wrappings::wrapping_version.eq(lookup_wrapping_version))
            .select(bounded_wrapping_columns!())
            .first::<StoredWrappingRow>(conn)
            .optional()?
        else {
            return Ok(None);
        };
        row.into_validated()
            .ok_or(UserSeedWrappingError::StorageIntegrity)
            .map(Some)
    }

    /// Counts the wraps of one credential kind for a user without reading
    /// any wrap data.
    pub fn count_for_user_and_kind(
        conn: &mut PgConnection,
        lookup_user_id: Uuid,
        lookup_credential_kind: &str,
    ) -> Result<i64, UserSeedWrappingError> {
        user_seed_wrappings::table
            .filter(user_seed_wrappings::user_id.eq(lookup_user_id))
            .filter(user_seed_wrappings::credential_kind.eq(lookup_credential_kind))
            .count()
            .get_result(conn)
            .map_err(UserSeedWrappingError::DatabaseError)
    }

    /// Loads the bijection identity of every wrap of one credential kind for
    /// a user: lookup hash and wrapping version, never `seed_enc`. Oversized
    /// hashes become NULL in SQL, and the read fails closed instead of
    /// silently truncating when a kind holds more than
    /// `MAX_PASSKEYS_PER_USER` rows.
    pub fn get_references_for_user_and_kind(
        conn: &mut PgConnection,
        lookup_user_id: Uuid,
        lookup_credential_kind: &str,
    ) -> Result<Vec<SeedWrapReference>, UserSeedWrappingError> {
        let rows = user_seed_wrappings::table
            .filter(user_seed_wrappings::user_id.eq(lookup_user_id))
            .filter(user_seed_wrappings::credential_kind.eq(lookup_credential_kind))
            .select((
                case_when(
                    octet_length(user_seed_wrappings::credential_lookup_hash).eq(32),
                    user_seed_wrappings::credential_lookup_hash,
                ),
                user_seed_wrappings::wrapping_version,
            ))
            .order(user_seed_wrappings::id.asc())
            .limit(MAX_PASSKEYS_PER_USER + 1)
            .load::<StoredWrapReferenceRow>(conn)?;
        if rows.len() > MAX_PASSKEYS_PER_USER as usize {
            return Err(UserSeedWrappingError::StorageIntegrity);
        }
        rows.into_iter()
            .map(|row| {
                row.into_validated()
                    .ok_or(UserSeedWrappingError::StorageIntegrity)
            })
            .collect()
    }

    pub fn delete_for_user(
        conn: &mut PgConnection,
        lookup_user_id: Uuid,
    ) -> Result<usize, UserSeedWrappingError> {
        diesel::delete(
            user_seed_wrappings::table.filter(user_seed_wrappings::user_id.eq(lookup_user_id)),
        )
        .execute(conn)
        .map_err(UserSeedWrappingError::DatabaseError)
    }

    pub fn delete_for_user_and_kind(
        conn: &mut PgConnection,
        lookup_user_id: Uuid,
        lookup_credential_kind: &str,
    ) -> Result<usize, UserSeedWrappingError> {
        diesel::delete(
            user_seed_wrappings::table
                .filter(user_seed_wrappings::user_id.eq(lookup_user_id))
                .filter(user_seed_wrappings::credential_kind.eq(lookup_credential_kind)),
        )
        .execute(conn)
        .map_err(UserSeedWrappingError::DatabaseError)
    }

    pub fn delete_by_credential(
        conn: &mut PgConnection,
        lookup_user_id: Uuid,
        lookup_credential_kind: &str,
        lookup_credential_hash: &[u8],
        lookup_wrapping_version: i16,
    ) -> Result<usize, UserSeedWrappingError> {
        diesel::delete(
            user_seed_wrappings::table
                .filter(user_seed_wrappings::user_id.eq(lookup_user_id))
                .filter(user_seed_wrappings::credential_kind.eq(lookup_credential_kind))
                .filter(user_seed_wrappings::credential_lookup_hash.eq(lookup_credential_hash))
                .filter(user_seed_wrappings::wrapping_version.eq(lookup_wrapping_version)),
        )
        .execute(conn)
        .map_err(UserSeedWrappingError::DatabaseError)
    }
}

#[derive(Insertable, Clone, Debug)]
#[diesel(table_name = user_seed_wrappings)]
pub struct NewUserSeedWrapping {
    pub user_id: Uuid,
    pub credential_kind: String,
    pub credential_lookup_hash: Vec<u8>,
    pub wrapping_version: i16,
    pub seed_enc: Vec<u8>,
}

impl NewUserSeedWrapping {
    pub fn new(
        user_id: Uuid,
        credential_kind: impl Into<String>,
        credential_lookup_hash: Vec<u8>,
        wrapping_version: i16,
        seed_enc: Vec<u8>,
    ) -> Self {
        Self {
            user_id,
            credential_kind: credential_kind.into(),
            credential_lookup_hash,
            wrapping_version,
            seed_enc,
        }
    }

    pub fn insert(
        &self,
        conn: &mut PgConnection,
    ) -> Result<UserSeedWrapping, UserSeedWrappingError> {
        diesel::insert_into(user_seed_wrappings::table)
            .values(self)
            .get_result::<UserSeedWrapping>(conn)
            .map_err(UserSeedWrappingError::DatabaseError)
    }

    pub fn upsert_by_credential(
        &self,
        conn: &mut PgConnection,
    ) -> Result<UserSeedWrapping, UserSeedWrappingError> {
        diesel::insert_into(user_seed_wrappings::table)
            .values(self)
            .on_conflict((
                user_seed_wrappings::user_id,
                user_seed_wrappings::credential_kind,
                user_seed_wrappings::credential_lookup_hash,
                user_seed_wrappings::wrapping_version,
            ))
            .do_update()
            .set((
                user_seed_wrappings::seed_enc.eq(excluded(user_seed_wrappings::seed_enc)),
                user_seed_wrappings::updated_at.eq(diesel::dsl::now),
            ))
            .get_result::<UserSeedWrapping>(conn)
            .map_err(UserSeedWrappingError::DatabaseError)
    }
}
