use crate::models::schema::user_api_keys;
use chrono::{DateTime, Utc};
use diesel::prelude::*;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

pub const MAX_API_KEYS_PER_USER: i64 = 50;
pub const MAX_TOTAL_API_KEY_ROWS_PER_USER: i64 = 1000;

#[derive(Error, Debug)]
pub enum UserApiKeyError {
    #[error("Database error: {0}")]
    DatabaseError(#[from] diesel::result::Error),
    #[error("API key with this name already exists")]
    DuplicateName,
    #[error("API key not found")]
    NotFound,
    #[error("API key limit reached for this account")]
    LimitExceeded,
}

#[derive(Queryable, Serialize, Deserialize, Clone)]
#[diesel(check_for_backend(diesel::pg::Pg))]
#[diesel(table_name = user_api_keys)]
pub struct UserApiKey {
    pub id: i32,
    pub user_id: Uuid,
    #[serde(skip_serializing)]
    pub key_hash: Option<String>,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub public_id: Uuid,
    pub revoked_at: Option<DateTime<Utc>>,
}

impl std::fmt::Debug for UserApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserApiKey")
            .field("id", &self.id)
            .field("public_id", &self.public_id)
            .field("user_id", &self.user_id)
            .field("key_hash", &"<redacted>")
            .field("name", &self.name)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .field("revoked_at", &self.revoked_at)
            .finish()
    }
}

#[derive(Insertable)]
#[diesel(table_name = user_api_keys)]
pub struct NewUserApiKey {
    pub user_id: Uuid,
    pub key_hash: Option<String>,
    pub name: String,
}

impl std::fmt::Debug for NewUserApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewUserApiKey")
            .field("user_id", &self.user_id)
            .field("key_hash", &"<redacted>")
            .field("name", &self.name)
            .finish()
    }
}

impl NewUserApiKey {
    pub fn new(user_id: Uuid, key_hash: String, name: String) -> Self {
        Self {
            user_id,
            key_hash: Some(key_hash),
            name,
        }
    }

    pub fn insert_capped(
        self,
        conn: &mut PgConnection,
        max_keys: i64,
    ) -> Result<UserApiKey, UserApiKeyError> {
        use crate::models::schema::users;

        conn.transaction(|conn| {
            // Serialize concurrent API-key creations for the same user so the
            // per-account cap cannot be raced.
            let exists = users::table
                .filter(users::uuid.eq(self.user_id))
                .select(users::uuid)
                .for_update()
                .first::<Uuid>(conn)
                .optional()?;
            if exists.is_none() {
                return Err(UserApiKeyError::DatabaseError(
                    diesel::result::Error::NotFound,
                ));
            }
            let active_count: i64 = user_api_keys::table
                .filter(user_api_keys::user_id.eq(self.user_id))
                .filter(user_api_keys::revoked_at.is_null())
                .count()
                .get_result(conn)?;
            if active_count >= max_keys {
                return Err(UserApiKeyError::LimitExceeded);
            }
            let total_count: i64 = user_api_keys::table
                .filter(user_api_keys::user_id.eq(self.user_id))
                .count()
                .get_result(conn)?;
            if total_count >= MAX_TOTAL_API_KEY_ROWS_PER_USER {
                return Err(UserApiKeyError::LimitExceeded);
            }
            self.insert(conn)
        })
    }

    pub fn insert(self, conn: &mut PgConnection) -> Result<UserApiKey, UserApiKeyError> {
        diesel::insert_into(user_api_keys::table)
            .values(&self)
            .get_result(conn)
            .map_err(|e| match e {
                diesel::result::Error::DatabaseError(
                    diesel::result::DatabaseErrorKind::UniqueViolation,
                    ref info,
                ) if matches!(
                    info.constraint_name(),
                    Some("uq_user_api_keys_active_user_name" | "user_api_keys_user_id_name_key")
                ) =>
                {
                    UserApiKeyError::DuplicateName
                }
                _ => UserApiKeyError::DatabaseError(e),
            })
    }
}

impl UserApiKey {
    pub fn get_by_id(conn: &mut PgConnection, id: i32) -> Result<Option<Self>, UserApiKeyError> {
        user_api_keys::table
            .filter(user_api_keys::id.eq(id))
            .first::<Self>(conn)
            .optional()
            .map_err(UserApiKeyError::DatabaseError)
    }

    pub fn get_by_key_hash(
        conn: &mut PgConnection,
        key_hash: &str,
    ) -> Result<Option<Self>, UserApiKeyError> {
        user_api_keys::table
            .filter(user_api_keys::key_hash.eq(key_hash))
            .filter(user_api_keys::revoked_at.is_null())
            .first::<Self>(conn)
            .optional()
            .map_err(UserApiKeyError::DatabaseError)
    }

    pub fn get_all_for_user(
        conn: &mut PgConnection,
        user_id: Uuid,
    ) -> Result<Vec<Self>, UserApiKeyError> {
        user_api_keys::table
            .filter(user_api_keys::user_id.eq(user_id))
            .filter(user_api_keys::revoked_at.is_null())
            .load::<Self>(conn)
            .map_err(UserApiKeyError::DatabaseError)
    }

    pub fn get_all_for_user_including_revoked(
        conn: &mut PgConnection,
        user_id: Uuid,
    ) -> Result<Vec<Self>, UserApiKeyError> {
        user_api_keys::table
            .filter(user_api_keys::user_id.eq(user_id))
            .load::<Self>(conn)
            .map_err(UserApiKeyError::DatabaseError)
    }

    pub fn delete(self, conn: &mut PgConnection) -> Result<(), UserApiKeyError> {
        Self::delete_by_id(conn, self.id)
    }

    pub fn delete_by_id(conn: &mut PgConnection, id: i32) -> Result<(), UserApiKeyError> {
        let rows_affected = diesel::update(
            user_api_keys::table
                .filter(user_api_keys::id.eq(id))
                .filter(user_api_keys::revoked_at.is_null()),
        )
        .set((
            user_api_keys::revoked_at.eq(Some(Utc::now())),
            user_api_keys::key_hash.eq(None::<String>),
        ))
        .execute(conn)
        .map_err(UserApiKeyError::DatabaseError)?;

        if rows_affected == 0 {
            Err(UserApiKeyError::NotFound)
        } else {
            Ok(())
        }
    }

    pub fn delete_by_name_and_user(
        conn: &mut PgConnection,
        name: &str,
        user_id: Uuid,
    ) -> Result<(), UserApiKeyError> {
        let rows_affected = diesel::update(
            user_api_keys::table
                .filter(user_api_keys::name.eq(name))
                .filter(user_api_keys::user_id.eq(user_id))
                .filter(user_api_keys::revoked_at.is_null()),
        )
        .set((
            user_api_keys::revoked_at.eq(Some(Utc::now())),
            user_api_keys::key_hash.eq(None::<String>),
        ))
        .execute(conn)
        .map_err(UserApiKeyError::DatabaseError)?;

        if rows_affected == 0 {
            Err(UserApiKeyError::NotFound)
        } else {
            Ok(())
        }
    }

    pub fn revoke_all_for_user(
        conn: &mut PgConnection,
        user_id: Uuid,
    ) -> Result<usize, UserApiKeyError> {
        diesel::update(
            user_api_keys::table
                .filter(user_api_keys::user_id.eq(user_id))
                .filter(user_api_keys::revoked_at.is_null()),
        )
        .set((
            user_api_keys::revoked_at.eq(Some(Utc::now())),
            user_api_keys::key_hash.eq(None::<String>),
        ))
        .execute(conn)
        .map_err(UserApiKeyError::DatabaseError)
    }
}
