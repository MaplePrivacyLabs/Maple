//! CHECK expressions owned by the accepted schema versions.
//!
//! SQLite discards CHECK expression trees while loading a read-only btree, so
//! its integrity_check cannot validate them. Keep the actual checker read-only
//! and scan these fixed predicates instead. Tests compare this catalog with
//! the complete trusted migration schema; no SQL is taken from the checked DB.

use rusqlite::{Connection, OptionalExtension};

use super::{FindingKind, IntegrityFinding, IntegrityTable, MAX_FINDINGS, finding};
use crate::store::schema;

struct Constraints {
    table: &'static str,
    finding: IntegrityTable,
    removed: Option<i64>,
    // The first schema version containing each predicate.
    checks: &'static [(i64, &'static str)],
}

const CONSTRAINTS: &[Constraints] = &[
    Constraints {
        table: "accounts",
        finding: IntegrityTable::Accounts,
        removed: None,
        checks: &[(1, "deletion_phase IN ('pending_server', 'confirmed')")],
    },
    Constraints {
        table: "credentials",
        finding: IntegrityTable::Credentials,
        removed: None,
        checks: &[
            (1, "slot = 1"),
            (7, "auth_kind IN ('user', 'managed_work_host')"),
        ],
    },
    Constraints {
        table: "app_settings",
        finding: IntegrityTable::AppSettings,
        removed: None,
        checks: &[(1, "json_valid(value)")],
    },
    Constraints {
        table: "account_settings",
        finding: IntegrityTable::AccountSettings,
        removed: None,
        checks: &[(1, "json_valid(value)")],
    },
    Constraints {
        table: "projects",
        finding: IntegrityTable::Projects,
        removed: None,
        checks: &[
            (1, "trusted IN (0, 1)"),
            (1, "json_valid(mcp_defaults)"),
            (2, "name_revision >= 0"),
        ],
    },
    Constraints {
        table: "mcp_servers",
        finding: IntegrityTable::McpServers,
        removed: None,
        checks: &[(1, "json_valid(definition)")],
    },
    Constraints {
        table: "mcp_server_secrets",
        finding: IntegrityTable::McpServerSecrets,
        removed: None,
        checks: &[(1, "kind IN ('env', 'header')"), (1, "length(target) = 32")],
    },
    Constraints {
        table: "mcp_oauth_credentials",
        finding: IntegrityTable::McpOAuthCredentials,
        removed: None,
        checks: &[
            (5, "length(target) = 32"),
            (5, "length(generation) = 32"),
            (5, "revision >= 0"),
            (
                5,
                "payload IS NULL OR (length(payload) > 0 AND length(payload) <= 65536)",
            ),
        ],
    },
    Constraints {
        table: "tasks",
        finding: IntegrityTable::Tasks,
        removed: None,
        checks: &[
            (1, "kind IN ('desktop', 'acp')"),
            (1, "state IN ('active', 'settled', 'archived')"),
            (1, "provisional IN (0, 1)"),
            (1, "json_valid(settings)"),
            (1, "pi_header IS NULL OR json_valid(pi_header)"),
            (1, "context_base IS NULL OR json_valid(context_base)"),
        ],
    },
    Constraints {
        table: "blobs",
        finding: IntegrityTable::Blobs,
        removed: Some(4),
        checks: &[(1, "length(sha256) = 32")],
    },
    Constraints {
        table: "file_attachments",
        finding: IntegrityTable::FileAttachments,
        removed: None,
        checks: &[
            (3, "length(public_id) = 32"),
            (3, "size >= 0 AND size <= 31457280"),
            (3, "length(sha256) = 64"),
            (3, "state IN ('uploading', 'ready', 'cancelled')"),
            (3, "bound IN (0, 1)"),
        ],
    },
    Constraints {
        table: "send_receipts",
        finding: IntegrityTable::SendReceipts,
        removed: None,
        checks: &[
            (1, "result IS NULL OR json_valid(result)"),
            (1, "interrupted IN (0, 1)"),
        ],
    },
    Constraints {
        table: "remote_identities",
        finding: IntegrityTable::RemoteIdentities,
        removed: None,
        checks: &[(1, "length(secret) = 32"), (1, "json_valid(record)")],
    },
    Constraints {
        table: "sandbox_provider_credentials",
        finding: IntegrityTable::SandboxProviderCredentials,
        removed: None,
        checks: &[
            (
                7,
                "length(provider_kind) > 0 AND length(provider_kind) <= 64",
            ),
            (7, "length(generation) = 32"),
            (7, "revision >= 0"),
            (
                7,
                "payload IS NULL OR (length(payload) > 0 AND length(payload) <= 65536)",
            ),
        ],
    },
    Constraints {
        table: "sandbox_provider_resources",
        finding: IntegrityTable::SandboxProviderResources,
        removed: None,
        checks: &[
            (
                7,
                "length(provider_kind) > 0 AND length(provider_kind) <= 64",
            ),
            (
                7,
                "length(resource_key) > 0 AND length(resource_key) <= 256",
            ),
            (
                7,
                "length(display_name) > 0 AND length(display_name) <= 128",
            ),
            (7, "json_valid(metadata)"),
            (
                7,
                "secret_blob IS NULL OR (length(secret_blob) > 0 AND length(secret_blob) <= 65536)",
            ),
        ],
    },
];

pub(super) fn collect(
    connection: &Connection,
    findings: &mut Vec<IntegrityFinding>,
    mut stopped: impl FnMut() -> bool,
) -> rusqlite::Result<()> {
    if !connection.is_readonly("main")? {
        return Ok(());
    }
    let version: i64 =
        connection.pragma_query_value(Some("main"), "user_version", |row| row.get(0))?;
    if !(1..=schema::VERSION).contains(&version) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    for table in CONSTRAINTS {
        if table.removed.is_some_and(|removed| version >= removed) {
            continue;
        }
        if findings.len() >= MAX_FINDINGS {
            break;
        }
        if stopped() {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
                None,
            ));
        }
        // NOT(NULL) is NULL, matching SQLite CHECK's accepted NULL result.
        // OR preserves independent constraints when one accepts NULL and
        // another is false. All identifiers and expressions are static here.
        let predicate = table
            .checks
            .iter()
            .filter(|(since, _)| *since <= version)
            .map(|(_, expression)| format!("NOT ({expression})"))
            .collect::<Vec<_>>()
            .join(" OR ");
        if predicate.is_empty() {
            continue;
        }
        let sql = format!(
            "SELECT 1 FROM main.\"{}\" NOT INDEXED WHERE {predicate} LIMIT 1",
            table.table,
        );
        if connection
            .query_row(&sql, [], |row| row.get::<_, i64>(0))
            .optional()?
            .is_some()
        {
            let mut found = finding(FindingKind::Constraint);
            found.table = Some(table.finding);
            findings.push(found);
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "integrity_constraints_tests.rs"]
mod tests;
