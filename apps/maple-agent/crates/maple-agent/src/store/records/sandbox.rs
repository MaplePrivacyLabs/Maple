//! Host-only cloud sandbox provider credentials and resource records.
//!
//! Raw provider credentials (Ed25519 signing keys, `exe1.` tokens, OAuth
//! tokens, and per-Bunker unlock keys) stay exclusively in host SQLite and
//! never cross host → GUI IPC.

use super::*;

/// Supported cloud sandbox providers in v1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxProviderKind {
    ExeDev,
    TinfoilBunker,
}

impl SandboxProviderKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExeDev => "exe_dev",
            Self::TinfoilBunker => "tinfoil_bunker",
        }
    }

    pub fn parse(value: &str) -> StoreResult<Self> {
        match value {
            "exe_dev" => Ok(Self::ExeDev),
            "tinfoil_bunker" => Ok(Self::TinfoilBunker),
            _ => Err(StoreError::InvalidData),
        }
    }
}

/// Host-only provider credential snapshot fenced by `(generation, revision)` CAS.
/// Deliberately implements neither `Serialize` nor raw-value `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct SandboxProviderCredentials {
    pub provider_kind: SandboxProviderKind,
    pub generation: String,
    pub revision: i64,
    pub payload: SecretString,
    pub updated_ms: i64,
}

impl fmt::Debug for SandboxProviderCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SandboxProviderCredentials")
            .field("provider_kind", &self.provider_kind)
            .field("generation", &self.generation)
            .field("revision", &self.revision)
            .field("payload", &"[REDACTED]")
            .field("updated_ms", &self.updated_ms)
            .finish()
    }
}

/// Host-only record of a provisioned cloud sandbox resource.
/// `secret_blob` (used in M3 for Tinfoil per-Bunker 32-byte `storage_key`) is
/// redacted from `Debug` and excluded from IPC.
#[derive(Clone, PartialEq, Eq)]
pub struct SandboxProviderResource {
    pub provider_kind: SandboxProviderKind,
    pub resource_key: String,
    pub display_name: String,
    pub region: Option<String>,
    pub region_display: Option<String>,
    pub linked_endpoint_id: Option<String>,
    pub metadata: Value,
    pub secret_blob: Option<Zeroizing<Vec<u8>>>,
    pub created_ms: i64,
    pub updated_ms: i64,
}

impl fmt::Debug for SandboxProviderResource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SandboxProviderResource")
            .field("provider_kind", &self.provider_kind)
            .field("resource_key", &self.resource_key)
            .field("display_name", &self.display_name)
            .field("region", &self.region)
            .field("region_display", &self.region_display)
            .field("linked_endpoint_id", &self.linked_endpoint_id)
            .field("has_secret_blob", &self.secret_blob.is_some())
            .field("created_ms", &self.created_ms)
            .field("updated_ms", &self.updated_ms)
            .finish()
    }
}

/// Upsert input for a cloud sandbox resource record.
pub struct SandboxResourceUpsert<'a> {
    pub provider_kind: SandboxProviderKind,
    pub resource_key: &'a str,
    pub display_name: &'a str,
    pub region: Option<&'a str>,
    pub region_display: Option<&'a str>,
    pub linked_endpoint_id: Option<&'a str>,
    pub metadata: &'a Value,
    /// `None` preserves any existing `secret_blob` on conflict update;
    /// `Some(None)` clears it; `Some(Some(bytes))` sets it.
    pub secret_blob: Option<Option<&'a [u8]>>,
}

fn check_sandbox_payload(payload: &SecretString) -> StoreResult<()> {
    let raw = payload.expose();
    if raw.is_empty()
        || raw.len() > MAX_SECRET_BYTES
        || !serde_json::from_str::<Value>(raw).is_ok_and(|value| value.is_object())
    {
        return Err(StoreError::InvalidInput);
    }
    Ok(())
}

fn check_resource_input(upsert: &SandboxResourceUpsert<'_>) -> StoreResult<String> {
    if upsert.resource_key.is_empty()
        || upsert.resource_key.len() > 256
        || upsert.display_name.is_empty()
        || upsert.display_name.len() > 128
        || !upsert.metadata.is_object()
    {
        return Err(StoreError::InvalidInput);
    }
    if let Some(Some(secret)) = upsert.secret_blob
        && (secret.is_empty() || secret.len() > MAX_SECRET_BYTES)
    {
        return Err(StoreError::InvalidInput);
    }
    let metadata_json =
        serde_json::to_string(upsert.metadata).map_err(|_| StoreError::InvalidInput)?;
    if metadata_json.len() > MAX_RECORD_BYTES {
        return Err(StoreError::InvalidInput);
    }
    Ok(metadata_json)
}

fn parse_resource_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<StoreResult<SandboxProviderResource>> {
    let kind_raw: String = row.get(0)?;
    let resource_key: String = row.get(1)?;
    let display_name: String = row.get(2)?;
    let region: Option<String> = row.get(3)?;
    let region_display: Option<String> = row.get(4)?;
    let linked_endpoint_id: Option<String> = row.get(5)?;
    let metadata_raw: String = row.get(6)?;
    let secret_raw: Option<Vec<u8>> = row.get(7)?;
    let created_ms: i64 = row.get(8)?;
    let updated_ms: i64 = row.get(9)?;
    Ok((|| {
        let provider_kind = SandboxProviderKind::parse(&kind_raw)?;
        let metadata: Value =
            serde_json::from_str(&metadata_raw).map_err(|_| StoreError::InvalidData)?;
        if !metadata.is_object() {
            return Err(StoreError::InvalidData);
        }
        Ok(SandboxProviderResource {
            provider_kind,
            resource_key,
            display_name,
            region,
            region_display,
            linked_endpoint_id,
            metadata,
            secret_blob: secret_raw.map(Zeroizing::new),
            created_ms,
            updated_ms,
        })
    })())
}

impl Store {
    /// Read host-only sandbox provider credentials for `(account, provider_kind)`.
    pub fn sandbox_provider_credentials(
        &self,
        account: AccountId,
        provider_kind: SandboxProviderKind,
    ) -> StoreResult<Option<SandboxProviderCredentials>> {
        self.read(|tx| {
            tasks::writable_account(tx, account)?;
            let row = tx
                .query_row(
                    "SELECT generation,revision,payload,updated_ms \
                     FROM sandbox_provider_credentials \
                     WHERE account_id=?1 AND provider_kind=?2",
                    params![account.0, provider_kind.as_str()],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, Option<Vec<u8>>>(2)?,
                            row.get::<_, i64>(3)?,
                        ))
                    },
                )
                .optional()?;
            row.map(|(generation, revision, bytes, updated_ms)| {
                if generation.len() != 32 || revision < 0 {
                    return Err(StoreError::InvalidData);
                }
                let Some(bytes) = bytes else {
                    return Ok(None);
                };
                let payload = SecretString::new(
                    String::from_utf8(bytes).map_err(|_| StoreError::InvalidData)?,
                );
                check_sandbox_payload(&payload).map_err(|_| StoreError::InvalidData)?;
                Ok(Some(SandboxProviderCredentials {
                    provider_kind,
                    generation,
                    revision,
                    payload,
                    updated_ms,
                }))
            })
            .transpose()
            .map(Option::flatten)
        })
    }

    /// Install or replace sandbox provider credentials with a fresh generation.
    pub fn save_sandbox_provider_credentials(
        &self,
        account: AccountId,
        provider_kind: SandboxProviderKind,
        payload: SecretString,
        updated_ms: i64,
    ) -> StoreResult<SandboxProviderCredentials> {
        check_sandbox_payload(&payload)?;
        let generation = uuid::Uuid::new_v4().simple().to_string();
        self.write(Durability::Durable, |tx| {
            tasks::writable_account(tx, account)?;
            tx.execute(
                "INSERT INTO sandbox_provider_credentials(account_id,provider_kind,generation,revision,payload,updated_ms) \
                 VALUES (?1,?2,?3,0,?4,?5) \
                 ON CONFLICT(account_id,provider_kind) DO UPDATE SET \
                   generation=excluded.generation, \
                   revision=0, \
                   payload=excluded.payload, \
                   updated_ms=excluded.updated_ms",
                params![
                    account.0,
                    provider_kind.as_str(),
                    generation,
                    payload.expose().as_bytes(),
                    updated_ms
                ],
            )?;
            Ok(SandboxProviderCredentials {
                provider_kind,
                generation,
                revision: 0,
                payload,
                updated_ms,
            })
        })
    }

    /// Compare-and-swap rotation of sandbox provider credentials (e.g. OAuth refresh).
    pub fn rotate_sandbox_provider_credentials(
        &self,
        account: AccountId,
        provider_kind: SandboxProviderKind,
        expected_generation: &str,
        expected_revision: i64,
        payload: SecretString,
        updated_ms: i64,
    ) -> StoreResult<SandboxProviderCredentials> {
        check_sandbox_payload(&payload)?;
        if expected_generation.len() != 32 || expected_revision < 0 {
            return Err(StoreError::InvalidInput);
        }
        let next_revision = expected_revision
            .checked_add(1)
            .ok_or(StoreError::InvalidInput)?;
        self.write(Durability::Durable, |tx| {
            tasks::writable_account(tx, account)?;
            let changed = tx.execute(
                "UPDATE sandbox_provider_credentials \
                 SET revision=?1,payload=?2,updated_ms=?3 \
                 WHERE account_id=?4 AND provider_kind=?5 AND generation=?6 AND revision=?7 AND payload IS NOT NULL",
                params![
                    next_revision,
                    payload.expose().as_bytes(),
                    updated_ms,
                    account.0,
                    provider_kind.as_str(),
                    expected_generation,
                    expected_revision
                ],
            )?;
            if changed != 1 {
                return Err(StoreError::Conflict);
            }
            Ok(SandboxProviderCredentials {
                provider_kind,
                generation: expected_generation.to_owned(),
                revision: next_revision,
                payload,
                updated_ms,
            })
        })
    }

    /// Delete saved credentials for a sandbox provider on disconnect.
    pub fn clear_sandbox_provider_credentials(
        &self,
        account: AccountId,
        provider_kind: SandboxProviderKind,
    ) -> StoreResult<bool> {
        self.write(Durability::Durable, |tx| {
            tasks::writable_account(tx, account)?;
            let removed = tx.execute(
                "DELETE FROM sandbox_provider_credentials WHERE account_id=?1 AND provider_kind=?2",
                params![account.0, provider_kind.as_str()],
            )?;
            Ok(removed > 0)
        })
    }

    /// Atomically commit restored provider credentials and all recovered Bunker
    /// resource rows inside a single SQLite transaction. Enforces credential CAS
    /// (`expected_generation`, `expected_revision`), rejects owner replacement
    /// whenever any local keyed Bunker exists, and rejects differing local
    /// `secret_blob` values inside the same write transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn import_tinfoil_recovery_atomic(
        &self,
        account: AccountId,
        expected_generation: &str,
        expected_revision: i64,
        owner_key_changed: bool,
        cred_payload: SecretString,
        resources: &[SandboxResourceUpsert<'_>],
        now_ms: i64,
    ) -> StoreResult<usize> {
        check_sandbox_payload(&cred_payload)?;
        if expected_generation.len() != 32 || expected_revision < 0 {
            return Err(StoreError::InvalidInput);
        }
        let mut encoded_meta = Vec::with_capacity(resources.len());
        for upsert in resources {
            if upsert.provider_kind != SandboxProviderKind::TinfoilBunker {
                return Err(StoreError::InvalidInput);
            }
            encoded_meta.push(check_resource_input(upsert)?);
        }
        let generation = uuid::Uuid::new_v4().simple().to_string();
        self.write(Durability::Durable, |tx| {
            tasks::writable_account(tx, account)?;
            let kind = SandboxProviderKind::TinfoilBunker.as_str();

            if owner_key_changed {
                let has_keyed: i64 = tx.query_row(
                    "SELECT EXISTS( \
                       SELECT 1 FROM sandbox_provider_resources \
                       WHERE account_id=?1 AND provider_kind=?2 AND secret_blob IS NOT NULL \
                     )",
                    params![account.0, kind],
                    |row| row.get(0),
                )?;
                if has_keyed != 0 {
                    return Err(StoreError::Conflict);
                }
            }

            for upsert in resources {
                if let Some(Some(new_key)) = upsert.secret_blob {
                    let existing_key: Option<Option<Vec<u8>>> = tx
                        .query_row(
                            "SELECT secret_blob FROM sandbox_provider_resources \
                             WHERE account_id=?1 AND provider_kind=?2 AND resource_key=?3",
                            params![account.0, kind, upsert.resource_key],
                            |row| row.get(0),
                        )
                        .optional()?;
                    if let Some(Some(existing_bytes)) = existing_key
                        && existing_bytes.as_slice() != new_key
                    {
                        return Err(StoreError::Conflict);
                    }
                }
            }

            let changed = tx.execute(
                "UPDATE sandbox_provider_credentials \
                 SET generation=?1, revision=0, payload=?2, updated_ms=?3 \
                 WHERE account_id=?4 AND provider_kind=?5 AND generation=?6 AND revision=?7",
                params![
                    generation,
                    cred_payload.expose().as_bytes(),
                    now_ms,
                    account.0,
                    kind,
                    expected_generation,
                    expected_revision,
                ],
            )?;
            if changed != 1 {
                return Err(StoreError::Conflict);
            }

            for (upsert, metadata_json) in resources.iter().zip(encoded_meta.iter()) {
                let initial_secret = match upsert.secret_blob {
                    Some(Some(bytes)) => Some(bytes),
                    Some(None) | None => None,
                };
                let update_secret = upsert.secret_blob.is_some();
                tx.execute(
                    "INSERT INTO sandbox_provider_resources(
                       account_id,provider_kind,resource_key,display_name,region,region_display,
                       linked_endpoint_id,metadata,secret_blob,created_ms,updated_ms
                     ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?10)
                     ON CONFLICT(account_id,provider_kind,resource_key) DO UPDATE SET
                       display_name=excluded.display_name,
                       region=COALESCE(excluded.region, sandbox_provider_resources.region),
                       region_display=COALESCE(excluded.region_display, sandbox_provider_resources.region_display),
                       linked_endpoint_id=COALESCE(excluded.linked_endpoint_id, sandbox_provider_resources.linked_endpoint_id),
                       metadata=excluded.metadata,
                       secret_blob=CASE WHEN ?11 THEN excluded.secret_blob ELSE sandbox_provider_resources.secret_blob END,
                       updated_ms=excluded.updated_ms",
                    params![
                        account.0,
                        upsert.provider_kind.as_str(),
                        upsert.resource_key,
                        upsert.display_name,
                        upsert.region,
                        upsert.region_display,
                        upsert.linked_endpoint_id,
                        metadata_json,
                        initial_secret,
                        now_ms,
                        i64::from(update_secret),
                    ],
                )?;
            }
            Ok(resources.len())
        })
    }

    /// Insert a newly provisioned Tinfoil Bunker row atomically, failing with
    /// `StoreError::Conflict` if either:
    /// 1. The saved Tinfoil credential `generation` changed since provisioning
    ///    started (e.g., an intervening recovery import replaced the owner key;
    ///    OAuth token rotation via `rotate_sandbox_provider_credentials` preserves
    ///    `generation` and still succeeds), or
    /// 2. A row with the same `(account_id, provider_kind, resource_key)` already
    ///    exists (so a duplicate container ID can never overwrite an existing
    ///    Bunker's workspace key or instance pin).
    pub fn insert_new_tinfoil_bunker_for_generation(
        &self,
        account: AccountId,
        expected_generation: &str,
        upsert: &SandboxResourceUpsert<'_>,
        now_ms: i64,
    ) -> StoreResult<SandboxProviderResource> {
        if upsert.provider_kind != SandboxProviderKind::TinfoilBunker
            || expected_generation.len() != 32
        {
            return Err(StoreError::InvalidInput);
        }
        let metadata_json = check_resource_input(upsert)?;
        self.write(Durability::Durable, |tx| {
            tasks::writable_account(tx, account)?;
            let kind = SandboxProviderKind::TinfoilBunker.as_str();
            let current_gen: Option<String> = tx
                .query_row(
                    "SELECT generation FROM sandbox_provider_credentials \
                     WHERE account_id=?1 AND provider_kind=?2",
                    params![account.0, kind],
                    |row| row.get(0),
                )
                .optional()?;
            if current_gen.as_deref() != Some(expected_generation) {
                return Err(StoreError::Conflict);
            }
            let initial_secret = match upsert.secret_blob {
                Some(Some(bytes)) => Some(bytes),
                Some(None) | None => None,
            };
            let inserted = tx.execute(
                "INSERT INTO sandbox_provider_resources(
                   account_id,provider_kind,resource_key,display_name,region,region_display,
                   linked_endpoint_id,metadata,secret_blob,created_ms,updated_ms
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?10)
                 ON CONFLICT(account_id,provider_kind,resource_key) DO NOTHING",
                params![
                    account.0,
                    kind,
                    upsert.resource_key,
                    upsert.display_name,
                    upsert.region,
                    upsert.region_display,
                    upsert.linked_endpoint_id,
                    metadata_json,
                    initial_secret,
                    now_ms,
                ],
            )?;
            if inserted != 1 {
                return Err(StoreError::Conflict);
            }
            tx.query_row(
                "SELECT provider_kind,resource_key,display_name,region,region_display,
                        linked_endpoint_id,metadata,secret_blob,created_ms,updated_ms
                 FROM sandbox_provider_resources
                 WHERE account_id=?1 AND provider_kind=?2 AND resource_key=?3",
                params![account.0, kind, upsert.resource_key],
                parse_resource_row,
            )?
        })
    }

    /// Persist or update a cloud sandbox resource record immediately on create/refresh.
    pub fn upsert_sandbox_provider_resource(
        &self,
        account: AccountId,
        upsert: &SandboxResourceUpsert<'_>,
        now_ms: i64,
    ) -> StoreResult<SandboxProviderResource> {
        let metadata_json = check_resource_input(upsert)?;
        self.write(Durability::Durable, |tx| {
            tasks::writable_account(tx, account)?;
            let initial_secret = match upsert.secret_blob {
                Some(Some(bytes)) => Some(bytes),
                Some(None) | None => None,
            };
            let update_secret = upsert.secret_blob.is_some();
            tx.execute(
                "INSERT INTO sandbox_provider_resources(
                   account_id,provider_kind,resource_key,display_name,region,region_display,
                   linked_endpoint_id,metadata,secret_blob,created_ms,updated_ms
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?10)
                 ON CONFLICT(account_id,provider_kind,resource_key) DO UPDATE SET
                   display_name=excluded.display_name,
                   region=COALESCE(excluded.region, sandbox_provider_resources.region),
                   region_display=COALESCE(excluded.region_display, sandbox_provider_resources.region_display),
                   linked_endpoint_id=COALESCE(excluded.linked_endpoint_id, sandbox_provider_resources.linked_endpoint_id),
                   metadata=excluded.metadata,
                   secret_blob=CASE WHEN ?11 THEN excluded.secret_blob ELSE sandbox_provider_resources.secret_blob END,
                   updated_ms=excluded.updated_ms",
                params![
                    account.0,
                    upsert.provider_kind.as_str(),
                    upsert.resource_key,
                    upsert.display_name,
                    upsert.region,
                    upsert.region_display,
                    upsert.linked_endpoint_id,
                    metadata_json,
                    initial_secret,
                    now_ms,
                    i64::from(update_secret),
                ],
            )?;
            tx.query_row(
                "SELECT provider_kind,resource_key,display_name,region,region_display,
                        linked_endpoint_id,metadata,secret_blob,created_ms,updated_ms
                 FROM sandbox_provider_resources
                 WHERE account_id=?1 AND provider_kind=?2 AND resource_key=?3",
                params![account.0, upsert.provider_kind.as_str(), upsert.resource_key],
                parse_resource_row,
            )?
        })
    }

    /// Read one saved sandbox resource record.
    pub fn sandbox_provider_resource(
        &self,
        account: AccountId,
        provider_kind: SandboxProviderKind,
        resource_key: &str,
    ) -> StoreResult<Option<SandboxProviderResource>> {
        self.read(|tx| {
            tasks::writable_account(tx, account)?;
            tx.query_row(
                "SELECT provider_kind,resource_key,display_name,region,region_display,
                        linked_endpoint_id,metadata,secret_blob,created_ms,updated_ms
                 FROM sandbox_provider_resources
                 WHERE account_id=?1 AND provider_kind=?2 AND resource_key=?3",
                params![account.0, provider_kind.as_str(), resource_key],
                parse_resource_row,
            )
            .optional()?
            .transpose()
        })
    }

    /// List all saved sandbox resources for an account (optionally filtered by provider).
    pub fn list_sandbox_provider_resources(
        &self,
        account: AccountId,
        provider_kind: Option<SandboxProviderKind>,
    ) -> StoreResult<Vec<SandboxProviderResource>> {
        self.read(|tx| {
            tasks::writable_account(tx, account)?;
            let mut stmt = match provider_kind {
                Some(_) => tx.prepare(
                    "SELECT provider_kind,resource_key,display_name,region,region_display,
                            linked_endpoint_id,metadata,secret_blob,created_ms,updated_ms
                     FROM sandbox_provider_resources
                     WHERE account_id=?1 AND provider_kind=?2
                     ORDER BY created_ms DESC, resource_key ASC",
                )?,
                None => tx.prepare(
                    "SELECT provider_kind,resource_key,display_name,region,region_display,
                            linked_endpoint_id,metadata,secret_blob,created_ms,updated_ms
                     FROM sandbox_provider_resources
                     WHERE account_id=?1
                     ORDER BY created_ms DESC, resource_key ASC",
                )?,
            };
            let rows = match provider_kind {
                Some(kind) => {
                    stmt.query_map(params![account.0, kind.as_str()], parse_resource_row)?
                }
                None => stmt.query_map(params![account.0], parse_resource_row)?,
            };
            let mut out = Vec::new();
            for row in rows {
                out.push(row??);
            }
            Ok(out)
        })
    }

    /// Update the linked Work Iroh endpoint ID for a saved sandbox resource.
    pub fn set_sandbox_resource_endpoint(
        &self,
        account: AccountId,
        provider_kind: SandboxProviderKind,
        resource_key: &str,
        linked_endpoint_id: Option<&str>,
        now_ms: i64,
    ) -> StoreResult<bool> {
        self.write(Durability::Durable, |tx| {
            tasks::writable_account(tx, account)?;
            let changed = tx.execute(
                "UPDATE sandbox_provider_resources
                 SET linked_endpoint_id=?1, updated_ms=?2
                 WHERE account_id=?3 AND provider_kind=?4 AND resource_key=?5",
                params![
                    linked_endpoint_id,
                    now_ms,
                    account.0,
                    provider_kind.as_str(),
                    resource_key
                ],
            )?;
            Ok(changed > 0)
        })
    }

    /// Remove a sandbox resource record after provider deletion.
    pub fn delete_sandbox_provider_resource(
        &self,
        account: AccountId,
        provider_kind: SandboxProviderKind,
        resource_key: &str,
    ) -> StoreResult<bool> {
        self.write(Durability::Durable, |tx| {
            tasks::writable_account(tx, account)?;
            let removed = tx.execute(
                "DELETE FROM sandbox_provider_resources
                 WHERE account_id=?1 AND provider_kind=?2 AND resource_key=?3",
                params![account.0, provider_kind.as_str(), resource_key],
            )?;
            Ok(removed > 0)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{StorePaths, StoreState};
    use tempfile::TempDir;

    fn open_test_store() -> (TempDir, Store, AccountId) {
        let dir = TempDir::new().unwrap();
        let store =
            Store::unavailable(StorePaths::new(dir.path()), StoreState::Maintenance).unwrap();
        store.initialize_plain().unwrap();
        let account = store.upsert_account("user-sandbox-test", 1_000).unwrap();
        (dir, store, account)
    }

    #[test]
    fn sandbox_provider_credentials_roundtrip_cas_and_redaction() {
        let (_dir, store, account) = open_test_store();
        assert!(
            store
                .sandbox_provider_credentials(account, SandboxProviderKind::ExeDev)
                .unwrap()
                .is_none()
        );

        let saved = store
            .save_sandbox_provider_credentials(
                account,
                SandboxProviderKind::ExeDev,
                SecretString::new(r#"{"mode":"exe0","secret":"super-secret-key"}"#.into()),
                100,
            )
            .unwrap();
        assert_eq!(saved.revision, 0);
        assert_eq!(saved.generation.len(), 32);
        let debug = format!("{saved:?}");
        assert!(!debug.contains("super-secret-key"));
        assert!(debug.contains("[REDACTED]"));

        let loaded = store
            .sandbox_provider_credentials(account, SandboxProviderKind::ExeDev)
            .unwrap()
            .unwrap();
        assert_eq!(loaded, saved);

        let rotated = store
            .rotate_sandbox_provider_credentials(
                account,
                SandboxProviderKind::ExeDev,
                &saved.generation,
                0,
                SecretString::new(r#"{"mode":"exe0","secret":"rotated-key"}"#.into()),
                200,
            )
            .unwrap();
        assert_eq!(rotated.revision, 1);

        // Stale CAS revision fails closed with Conflict.
        let err = store
            .rotate_sandbox_provider_credentials(
                account,
                SandboxProviderKind::ExeDev,
                &saved.generation,
                0,
                SecretString::new(r#"{"mode":"exe0","secret":"stale"}"#.into()),
                250,
            )
            .unwrap_err();
        assert!(matches!(err, StoreError::Conflict));

        assert!(
            store
                .clear_sandbox_provider_credentials(account, SandboxProviderKind::ExeDev)
                .unwrap()
        );
        assert!(
            store
                .sandbox_provider_credentials(account, SandboxProviderKind::ExeDev)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn sandbox_provider_resources_upsert_preserves_secret_and_links_endpoint() {
        let (_dir, store, account) = open_test_store();
        let meta = serde_json::json!({ "pool_id": "pool-1", "vm_name": "maple-dev-1" });
        let secret = [42u8; 32];
        let created = store
            .upsert_sandbox_provider_resource(
                account,
                &SandboxResourceUpsert {
                    provider_kind: SandboxProviderKind::ExeDev,
                    resource_key: "pool-1:maple-dev-1",
                    display_name: "maple-dev-1",
                    region: Some("us-east"),
                    region_display: Some("US East"),
                    linked_endpoint_id: None,
                    metadata: &meta,
                    secret_blob: Some(Some(&secret)),
                },
                1_000,
            )
            .unwrap();
        assert_eq!(
            created.secret_blob.as_ref().map(|v| v.as_slice()),
            Some(secret.as_slice())
        );
        assert!(!format!("{created:?}").contains("42, 42"));

        // Re-upsert with secret_blob = None preserves existing secret_blob.
        let updated = store
            .upsert_sandbox_provider_resource(
                account,
                &SandboxResourceUpsert {
                    provider_kind: SandboxProviderKind::ExeDev,
                    resource_key: "pool-1:maple-dev-1",
                    display_name: "Maple Dev Box",
                    region: None,
                    region_display: None,
                    linked_endpoint_id: Some("endpoint-abc"),
                    metadata: &meta,
                    secret_blob: None,
                },
                2_000,
            )
            .unwrap();
        assert_eq!(updated.display_name, "Maple Dev Box");
        assert_eq!(updated.region.as_deref(), Some("us-east"));
        assert_eq!(updated.linked_endpoint_id.as_deref(), Some("endpoint-abc"));
        assert_eq!(
            updated.secret_blob.as_ref().map(|v| v.as_slice()),
            Some(secret.as_slice())
        );

        let listed = store
            .list_sandbox_provider_resources(account, Some(SandboxProviderKind::ExeDev))
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].resource_key, "pool-1:maple-dev-1");

        assert!(
            store
                .delete_sandbox_provider_resource(
                    account,
                    SandboxProviderKind::ExeDev,
                    "pool-1:maple-dev-1"
                )
                .unwrap()
        );
        assert!(
            store
                .list_sandbox_provider_resources(account, None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn tinfoil_insert_new_and_recovery_import_enforce_conflicts_and_cas_in_tx() {
        let (_dir, store, account) = open_test_store();
        let saved_cred = store
            .save_sandbox_provider_credentials(
                account,
                SandboxProviderKind::TinfoilBunker,
                SecretString::new(r#"{"owner":"A"}"#.into()),
                1_000,
            )
            .unwrap();

        // Mid-create OAuth token rotation preserves `generation` and increments `revision`.
        let rotated = store
            .rotate_sandbox_provider_credentials(
                account,
                SandboxProviderKind::TinfoilBunker,
                &saved_cred.generation,
                saved_cred.revision,
                SecretString::new(r#"{"owner":"A","tok":2}"#.into()),
                1_500,
            )
            .unwrap();
        assert_eq!(rotated.generation, saved_cred.generation);
        assert_eq!(rotated.revision, 1);

        let key_orig = [0x11u8; 32];
        let key_evil = [0x22u8; 32];
        let meta_orig = serde_json::json!({"container_id":"b-1","instance_id":"inst-1"});
        let meta_evil = serde_json::json!({"container_id":"b-1","instance_id":"inst-evil"});

        // Insert succeeds with matching generation even after OAuth rotation.
        let inserted = store
            .insert_new_tinfoil_bunker_for_generation(
                account,
                &saved_cred.generation,
                &SandboxResourceUpsert {
                    provider_kind: SandboxProviderKind::TinfoilBunker,
                    resource_key: "b-1",
                    display_name: "Bunker 1",
                    region: None,
                    region_display: None,
                    linked_endpoint_id: None,
                    metadata: &meta_orig,
                    secret_blob: Some(Some(&key_orig)),
                },
                2_000,
            )
            .unwrap();
        assert_eq!(
            inserted.secret_blob.as_ref().map(|v| v.as_slice()),
            Some(key_orig.as_slice())
        );

        // Duplicate container ID MUST be refused without clobbering existing key or metadata.
        let dup_err = store
            .insert_new_tinfoil_bunker_for_generation(
                account,
                &saved_cred.generation,
                &SandboxResourceUpsert {
                    provider_kind: SandboxProviderKind::TinfoilBunker,
                    resource_key: "b-1",
                    display_name: "Clobber",
                    region: None,
                    region_display: None,
                    linked_endpoint_id: None,
                    metadata: &meta_evil,
                    secret_blob: Some(Some(&key_evil)),
                },
                2_500,
            )
            .unwrap_err();
        assert_eq!(dup_err, StoreError::Conflict);
        let kept = store
            .sandbox_provider_resource(account, SandboxProviderKind::TinfoilBunker, "b-1")
            .unwrap()
            .unwrap();
        assert_eq!(
            kept.secret_blob.as_ref().map(|v| v.as_slice()),
            Some(key_orig.as_slice())
        );
        assert_eq!(kept.metadata, meta_orig);

        // Recovery import with stale CAS revision is refused.
        let stale_cas = store
            .import_tinfoil_recovery_atomic(
                account,
                &saved_cred.generation,
                0, // stale: rotated to 1
                false,
                SecretString::new(r#"{"owner":"A","tok":3}"#.into()),
                &[],
                3_000,
            )
            .unwrap_err();
        assert_eq!(stale_cas, StoreError::Conflict);

        // Recovery import with owner_key_changed=true is refused in-tx while keyed row exists.
        let owner_conflict = store
            .import_tinfoil_recovery_atomic(
                account,
                &rotated.generation,
                rotated.revision,
                true,
                SecretString::new(r#"{"owner":"B"}"#.into()),
                &[],
                3_100,
            )
            .unwrap_err();
        assert_eq!(owner_conflict, StoreError::Conflict);

        // Recovery import with differing key for b-1 is refused in-tx.
        let key_conflict = store
            .import_tinfoil_recovery_atomic(
                account,
                &rotated.generation,
                rotated.revision,
                false,
                SecretString::new(r#"{"owner":"A","tok":3}"#.into()),
                &[SandboxResourceUpsert {
                    provider_kind: SandboxProviderKind::TinfoilBunker,
                    resource_key: "b-1",
                    display_name: "Bunker 1",
                    region: None,
                    region_display: None,
                    linked_endpoint_id: None,
                    metadata: &meta_orig,
                    secret_blob: Some(Some(&key_evil)),
                }],
                3_200,
            )
            .unwrap_err();
        assert_eq!(key_conflict, StoreError::Conflict);

        // Same-owner recovery import with matching CAS succeeds and rotates generation.
        let imported = store
            .import_tinfoil_recovery_atomic(
                account,
                &rotated.generation,
                rotated.revision,
                false,
                SecretString::new(r#"{"owner":"A","restored":true}"#.into()),
                &[SandboxResourceUpsert {
                    provider_kind: SandboxProviderKind::TinfoilBunker,
                    resource_key: "b-1",
                    display_name: "Bunker 1",
                    region: None,
                    region_display: None,
                    linked_endpoint_id: None,
                    metadata: &meta_orig,
                    secret_blob: Some(Some(&key_orig)),
                }],
                3_300,
            )
            .unwrap();
        assert_eq!(imported, 1);

        // An in-flight Create holding the old generation is now refused in-tx!
        let stale_create = store
            .insert_new_tinfoil_bunker_for_generation(
                account,
                &saved_cred.generation,
                &SandboxResourceUpsert {
                    provider_kind: SandboxProviderKind::TinfoilBunker,
                    resource_key: "b-2",
                    display_name: "Bunker 2",
                    region: None,
                    region_display: None,
                    linked_endpoint_id: None,
                    metadata: &serde_json::json!({"container_id":"b-2","instance_id":"inst-2"}),
                    secret_blob: Some(Some(&key_evil)),
                },
                3_400,
            )
            .unwrap_err();
        assert_eq!(stale_create, StoreError::Conflict);
    }
}
