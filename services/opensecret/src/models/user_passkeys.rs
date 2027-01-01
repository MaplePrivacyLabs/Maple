use crate::models::schema::user_passkeys;
use crate::seed_wrapping::{PasswordLoginIdentifierKind, PasswordPasskeyFacts};
use chrono::{DateTime, Utc};
use diesel::prelude::*;
use thiserror::Error;
use uuid::Uuid;

/// Per-account cap on enrolled passkeys. Covers multi-device setups and
/// backup keys while bounding credential-list payloads and per-login checks.
pub const MAX_PASSKEYS_PER_USER: i64 = 16;
/// Maximum length of a passkey label in UTF-8 characters after trimming.
pub const MAX_PASSKEY_LABEL_CHARS: usize = 64;

#[derive(Error, Debug)]
pub enum UserPasskeyError {
    #[error("Database error: {0}")]
    DatabaseError(#[from] diesel::result::Error),
    #[error("Passkey not found for this account")]
    NotFound,
    #[error("Passkey limit reached for this account")]
    LimitExceeded,
    #[error("A passkey with this credential is already enrolled")]
    CredentialAlreadyEnrolled,
    #[error("Passkey label must be between 1 and 64 characters after trimming")]
    InvalidLabel,
    #[error("Passkey sign count did not advance monotonically")]
    SignCountNotMonotonic,
    #[error("Passkey backup_eligible flag changed after registration")]
    BackupEligibleChanged,
}

/// Trims a user-supplied passkey label and enforces the 1-64 UTF-8 character
/// bound (at most 64 UTF-8 characters). Returns the trimmed label.
pub fn validate_passkey_label(raw: &str) -> Result<String, UserPasskeyError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_PASSKEY_LABEL_CHARS {
        return Err(UserPasskeyError::InvalidLabel);
    }
    Ok(trimmed.to_owned())
}

/// An enrolled WebAuthn credential. `rp_id`, `credential_id`, `cose_alg` and
/// `public_key_data` are the enclave-authenticated cryptographic identity;
/// every other column is an untrusted DB hint, kept apart from the
/// enclave-authenticated cryptographic identity.
#[derive(Queryable, Clone, Debug)]
#[diesel(table_name = user_passkeys)]
pub struct UserPasskey {
    pub id: Uuid,
    pub project_id: i32,
    pub user_id: Uuid,
    pub rp_id: String,
    pub credential_id: Vec<u8>,
    pub cose_alg: String,
    pub public_key_data: Vec<u8>,
    pub sign_count: i64,
    /// Authenticator transport hints. PostgreSQL arrays always permit
    /// NULL elements, so the diesel mapping is `Vec<Option<String>>`;
    /// the server only ever writes non-empty transport names.
    pub transports: Vec<Option<String>>,
    pub backup_eligible: bool,
    pub backup_state: bool,
    pub label: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

impl UserPasskey {
    pub(crate) fn password_facts<'a>(
        &'a self,
        identifier_kind: PasswordLoginIdentifierKind,
        identifier: &'a str,
        verifier: &'a str,
    ) -> PasswordPasskeyFacts<'a> {
        PasswordPasskeyFacts {
            login_identifier_kind: identifier_kind,
            normalized_login_identifier: identifier,
            decrypted_password_verifier: verifier,
            rp_id: &self.rp_id,
            credential_id: &self.credential_id,
            canonical_public_key: &self.public_key_data,
        }
    }

    pub fn get_for_user(
        conn: &mut PgConnection,
        lookup_user_id: Uuid,
    ) -> Result<Vec<Self>, UserPasskeyError> {
        user_passkeys::table
            .filter(user_passkeys::user_id.eq(lookup_user_id))
            .order(user_passkeys::created_at.asc())
            .then_order_by(user_passkeys::id.asc())
            .load::<Self>(conn)
            .map_err(UserPasskeyError::DatabaseError)
    }

    pub fn get_by_id_for_user(
        conn: &mut PgConnection,
        lookup_user_id: Uuid,
        lookup_passkey_id: Uuid,
    ) -> Result<Option<Self>, UserPasskeyError> {
        user_passkeys::table
            .filter(user_passkeys::user_id.eq(lookup_user_id))
            .filter(user_passkeys::id.eq(lookup_passkey_id))
            .first::<Self>(conn)
            .optional()
            .map_err(UserPasskeyError::DatabaseError)
    }

    pub fn count_for_user(
        conn: &mut PgConnection,
        lookup_user_id: Uuid,
    ) -> Result<i64, UserPasskeyError> {
        user_passkeys::table
            .filter(user_passkeys::user_id.eq(lookup_user_id))
            .count()
            .get_result(conn)
            .map_err(UserPasskeyError::DatabaseError)
    }

    pub fn update_label_for_user(
        conn: &mut PgConnection,
        lookup_user_id: Uuid,
        lookup_passkey_id: Uuid,
        new_label: &str,
    ) -> Result<Self, UserPasskeyError> {
        let validated_label = validate_passkey_label(new_label)?;
        let updated = diesel::update(
            user_passkeys::table
                .filter(user_passkeys::user_id.eq(lookup_user_id))
                .filter(user_passkeys::id.eq(lookup_passkey_id)),
        )
        .set(user_passkeys::label.eq(validated_label))
        .get_result::<Self>(conn)
        .map_err(|e| match e {
            diesel::result::Error::NotFound => UserPasskeyError::NotFound,
            other => UserPasskeyError::DatabaseError(other),
        })?;
        Ok(updated)
    }

    /// Records post-verification authentication state atomically under
    /// `FOR UPDATE`. Re-checks sign-count monotonicity and `backup_eligible`
    /// immutability against the locked row so concurrent logins cannot record
    /// a downgraded counter or mutated backup eligibility. `last_used_at` is
    /// stamped by the database clock; `backup_eligible` is never modified.
    pub fn record_successful_authentication(
        conn: &mut PgConnection,
        lookup_user_id: Uuid,
        lookup_passkey_id: Uuid,
        new_sign_count: u32,
        asserted_backup_eligible: bool,
        new_backup_state: bool,
    ) -> Result<(), UserPasskeyError> {
        conn.transaction(|conn| {
            let current = user_passkeys::table
                .filter(user_passkeys::user_id.eq(lookup_user_id))
                .filter(user_passkeys::id.eq(lookup_passkey_id))
                .for_update()
                .first::<Self>(conn)
                .optional()?
                .ok_or(UserPasskeyError::NotFound)?;

            let stored_sign_count = u32::try_from(current.sign_count)
                .map_err(|_| UserPasskeyError::SignCountNotMonotonic)?;
            if !crate::passkeys::sign_count_is_monotonic(stored_sign_count, new_sign_count) {
                return Err(UserPasskeyError::SignCountNotMonotonic);
            }
            if !crate::passkeys::backup_eligible_is_unchanged(
                current.backup_eligible,
                asserted_backup_eligible,
            ) {
                return Err(UserPasskeyError::BackupEligibleChanged);
            }

            diesel::update(
                user_passkeys::table
                    .filter(user_passkeys::user_id.eq(lookup_user_id))
                    .filter(user_passkeys::id.eq(lookup_passkey_id)),
            )
            .set((
                user_passkeys::sign_count.eq(i64::from(new_sign_count)),
                user_passkeys::backup_state.eq(new_backup_state),
                user_passkeys::last_used_at.eq(diesel::dsl::now),
            ))
            .execute(conn)?;
            Ok(())
        })
    }

    pub fn delete_by_id_for_user(
        conn: &mut PgConnection,
        lookup_user_id: Uuid,
        lookup_passkey_id: Uuid,
    ) -> Result<(), UserPasskeyError> {
        let rows_affected = diesel::delete(
            user_passkeys::table
                .filter(user_passkeys::user_id.eq(lookup_user_id))
                .filter(user_passkeys::id.eq(lookup_passkey_id)),
        )
        .execute(conn)
        .map_err(UserPasskeyError::DatabaseError)?;
        if rows_affected == 0 {
            return Err(UserPasskeyError::NotFound);
        }
        Ok(())
    }

    pub fn delete_all_for_user(
        conn: &mut PgConnection,
        lookup_user_id: Uuid,
    ) -> Result<usize, UserPasskeyError> {
        diesel::delete(user_passkeys::table.filter(user_passkeys::user_id.eq(lookup_user_id)))
            .execute(conn)
            .map_err(UserPasskeyError::DatabaseError)
    }
}

#[derive(Insertable, Clone, Debug)]
#[diesel(table_name = user_passkeys)]
pub struct NewUserPasskey {
    pub id: Uuid,
    pub project_id: i32,
    pub user_id: Uuid,
    pub rp_id: String,
    pub credential_id: Vec<u8>,
    pub cose_alg: String,
    pub public_key_data: Vec<u8>,
    pub sign_count: i64,
    pub transports: Vec<Option<String>>,
    pub backup_eligible: bool,
    pub backup_state: bool,
    pub label: String,
}

impl NewUserPasskey {
    /// The `UserPasskey` row this record will read back as once inserted, so
    /// callers can verify reload parity before committing anything.
    pub(crate) fn as_stored_row(&self) -> UserPasskey {
        let now = Utc::now();
        UserPasskey {
            id: self.id,
            project_id: self.project_id,
            user_id: self.user_id,
            rp_id: self.rp_id.clone(),
            credential_id: self.credential_id.clone(),
            cose_alg: self.cose_alg.clone(),
            public_key_data: self.public_key_data.clone(),
            sign_count: self.sign_count,
            transports: self.transports.clone(),
            backup_eligible: self.backup_eligible,
            backup_state: self.backup_state,
            label: self.label.clone(),
            created_at: now,
            updated_at: now,
            last_used_at: None,
        }
    }

    /// Inserts a passkey while enforcing the per-account cap. Locks the
    /// owning `users` row `FOR UPDATE` first so concurrent enrollments for
    /// the same account cannot race past `MAX_PASSKEYS_PER_USER`.
    pub fn insert_capped(self, conn: &mut PgConnection) -> Result<UserPasskey, UserPasskeyError> {
        use crate::models::schema::users;

        conn.transaction(|conn| {
            let exists = users::table
                .filter(users::uuid.eq(self.user_id))
                .select(users::uuid)
                .for_update()
                .first::<Uuid>(conn)
                .optional()?;
            if exists.is_none() {
                return Err(UserPasskeyError::DatabaseError(
                    diesel::result::Error::NotFound,
                ));
            }
            let enrolled: i64 = user_passkeys::table
                .filter(user_passkeys::user_id.eq(self.user_id))
                .count()
                .get_result(conn)?;
            if enrolled >= MAX_PASSKEYS_PER_USER {
                return Err(UserPasskeyError::LimitExceeded);
            }
            diesel::insert_into(user_passkeys::table)
                .values(&self)
                .get_result::<UserPasskey>(conn)
                .map_err(|e| match e {
                    diesel::result::Error::DatabaseError(
                        diesel::result::DatabaseErrorKind::UniqueViolation,
                        ref info,
                    ) if info.constraint_name() == Some("idx_user_passkeys_credential") => {
                        UserPasskeyError::CredentialAlreadyEnrolled
                    }
                    other => UserPasskeyError::DatabaseError(other),
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passkey_label_is_trimmed_and_bounded() {
        assert_eq!(
            validate_passkey_label("  MacBook Touch ID  ").unwrap(),
            "MacBook Touch ID"
        );
        assert_eq!(validate_passkey_label("a").unwrap(), "a");
        assert_eq!(
            validate_passkey_label(&"x".repeat(MAX_PASSKEY_LABEL_CHARS)).unwrap(),
            "x".repeat(MAX_PASSKEY_LABEL_CHARS)
        );
    }

    #[test]
    fn passkey_label_rejects_empty_and_overlong_input() {
        assert!(matches!(
            validate_passkey_label("   "),
            Err(UserPasskeyError::InvalidLabel)
        ));
        assert!(matches!(
            validate_passkey_label(""),
            Err(UserPasskeyError::InvalidLabel)
        ));
        assert!(matches!(
            validate_passkey_label(&"x".repeat(MAX_PASSKEY_LABEL_CHARS + 1)),
            Err(UserPasskeyError::InvalidLabel)
        ));
    }

    #[test]
    fn passkey_label_counts_utf8_characters_not_bytes() {
        // 64 two-byte characters are 128 bytes but within the 64-char bound.
        let sixty_four_emoji: String = "😀".repeat(MAX_PASSKEY_LABEL_CHARS);
        assert_eq!(
            validate_passkey_label(&sixty_four_emoji).unwrap(),
            sixty_four_emoji
        );
        assert!(matches!(
            validate_passkey_label(&"😀".repeat(MAX_PASSKEY_LABEL_CHARS + 1)),
            Err(UserPasskeyError::InvalidLabel)
        ));
    }
}
