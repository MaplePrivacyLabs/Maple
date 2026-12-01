//! Durable Markdown notes. Scope is represented by exactly one owner: an
//! account for global notes, the originating task for session notes.

use rusqlite::{OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::tasks::account_setting_tx;
use crate::agent::{TOOLS_SETTING, memory_scope_enabled};

use super::{
    AccountId, Durability, Store, StoreError, StoreResult, now_ms, tasks::writable_account,
};

pub(crate) const MAX_MEMORY_BODY_BYTES: usize = 8192;
pub(crate) const MAX_MEMORY_QUERY_BYTES: usize = 512;
pub(crate) const MAX_MEMORY_ROWS: u16 = 50;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum MemoryScope {
    Global,
    Session,
}

impl MemoryScope {
    // All callers first resolve the active task inside the same transaction.
    // Session eligibility follows the owning task even during deferred collection.
    fn visible(self) -> &'static str {
        match self {
            Self::Global => "m.account_id=?1",
            Self::Session => {
                "m.task_id IN (
                SELECT id FROM tasks WHERE account_id=?1 AND project_id=?2 AND deleted_ms IS NULL
            )"
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct MemoryRecord {
    pub id: String,
    pub scope: MemoryScope,
    pub session_id: Option<String>,
    pub body: String,
    pub created_ms: i64,
    pub updated_ms: i64,
}

struct Caller {
    account: AccountId,
    task: i64,
    project: i64,
}

impl Caller {
    fn resolve(
        tx: &Transaction<'_>,
        account: AccountId,
        task: &str,
        scope: MemoryScope,
    ) -> StoreResult<Self> {
        writable_account(tx, account)?;
        // Read the switch inside this transaction so a queued write cannot
        // pass an earlier opt-in check after the user disables the tool.
        if !memory_scope_enabled(scope, account_setting_tx(tx, account, TOOLS_SETTING)?) {
            return Err(StoreError::Conflict);
        }
        tx.query_row(
            "SELECT id, project_id FROM tasks WHERE account_id=?1 AND uuid=?2 AND deleted_ms IS NULL",
            params![account.0, task],
            |row| Ok(Self { account, task: row.get(0)?, project: row.get(1)? }),
        )
        .optional()?
        .ok_or(StoreError::NotFound)
    }
}

const SELECT_NOTES: &str = "SELECT m.id, t.uuid, m.body, m.created_ms, m.updated_ms
    FROM memories m LEFT JOIN tasks t ON t.id=m.task_id";

fn record(row: &Row<'_>) -> rusqlite::Result<MemoryRecord> {
    let session_id: Option<String> = row.get(1)?;
    Ok(MemoryRecord {
        id: row.get(0)?,
        scope: if session_id.is_some() {
            MemoryScope::Session
        } else {
            MemoryScope::Global
        },
        session_id,
        body: row.get(2)?,
        created_ms: row.get(3)?,
        updated_ms: row.get(4)?,
    })
}

fn visible_note(
    tx: &Transaction<'_>,
    caller: &Caller,
    scope: MemoryScope,
    id: &str,
) -> StoreResult<Option<MemoryRecord>> {
    let sql = format!("{SELECT_NOTES} WHERE {} AND m.id=?3", scope.visible());
    Ok(tx
        .prepare_cached(&sql)?
        .query_row(params![caller.account.0, caller.project, id], record)
        .optional()?)
}

fn validate_body(body: &str) -> StoreResult<()> {
    if body.len() > MAX_MEMORY_BODY_BYTES || body.trim().is_empty() || body.contains('\0') {
        return Err(StoreError::InvalidInput);
    }
    Ok(())
}

fn validate_id(id: &str) -> StoreResult<()> {
    if id.len() != 36 || Uuid::parse_str(id).is_err() {
        return Err(StoreError::InvalidInput);
    }
    Ok(())
}

impl Store {
    pub(crate) fn create_memory(
        &self,
        account: AccountId,
        task: &str,
        scope: MemoryScope,
        body: &str,
    ) -> StoreResult<MemoryRecord> {
        validate_body(body)?;
        self.write(Durability::Durable, |tx| {
            let caller = Caller::resolve(tx, account, task, scope)?;
            let id = Uuid::new_v4().to_string();
            let now = now_ms();
            let (account_id, task_id) = match scope {
                MemoryScope::Global => (Some(account.0), None),
                MemoryScope::Session => (None, Some(caller.task)),
            };
            tx.execute(
                "INSERT INTO memories(id, account_id, task_id, body, created_ms, updated_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                params![id, account_id, task_id, body, now],
            )?;
            Ok(MemoryRecord {
                id,
                scope,
                session_id: task_id.map(|_| task.to_owned()),
                body: body.to_owned(),
                created_ms: now,
                updated_ms: now,
            })
        })
    }

    pub(crate) fn read_memory(
        &self,
        account: AccountId,
        task: &str,
        scope: MemoryScope,
        id: &str,
    ) -> StoreResult<Option<MemoryRecord>> {
        validate_id(id)?;
        self.read(|tx| visible_note(tx, &Caller::resolve(tx, account, task, scope)?, scope, id))
    }

    pub(crate) fn update_memory(
        &self,
        account: AccountId,
        task: &str,
        scope: MemoryScope,
        id: &str,
        body: &str,
    ) -> StoreResult<Option<MemoryRecord>> {
        validate_id(id)?;
        validate_body(body)?;
        self.write(Durability::Durable, |tx| {
            let caller = Caller::resolve(tx, account, task, scope)?;
            let Some(mut note) = visible_note(tx, &caller, scope, id)? else {
                return Ok(None);
            };
            note.updated_ms = now_ms();
            tx.execute(
                "UPDATE memories SET body=?1, updated_ms=?2 WHERE id=?3",
                params![body, note.updated_ms, id],
            )?;
            note.body = body.to_owned();
            Ok(Some(note))
        })
    }

    pub(crate) fn delete_memory(
        &self,
        account: AccountId,
        task: &str,
        scope: MemoryScope,
        id: &str,
    ) -> StoreResult<bool> {
        validate_id(id)?;
        self.write(Durability::Durable, |tx| {
            let caller = Caller::resolve(tx, account, task, scope)?;
            let sql = format!(
                "DELETE FROM memories AS m WHERE {} AND m.id=?3",
                scope.visible()
            );
            Ok(tx.execute(&sql, params![account.0, caller.project, id])? != 0)
        })
    }

    /// Most recently updated first. The query is a literal Unicode-lowercased substring;
    /// an empty query lists the selected scope. Search always reads current note bodies.
    pub(crate) fn list_memories(
        &self,
        account: AccountId,
        task: &str,
        scope: MemoryScope,
        query: &str,
        limit: u16,
    ) -> StoreResult<Vec<MemoryRecord>> {
        if query.len() > MAX_MEMORY_QUERY_BYTES
            || query.contains('\0')
            || !(1..=MAX_MEMORY_ROWS).contains(&limit)
        {
            return Err(StoreError::InvalidInput);
        }
        let query = query.trim().to_lowercase();
        self.read(|tx| {
            let caller = Caller::resolve(tx, account, task, scope)?;
            let sql = format!(
                "{SELECT_NOTES} WHERE {} AND (?3='' OR instr(maple_text_fold(m.body), ?3)>0)
                 ORDER BY m.updated_ms DESC, m.id LIMIT ?4",
                scope.visible(),
            );
            Ok(tx
                .prepare_cached(&sql)?
                .query_map(params![account.0, caller.project, query, limit], record)?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }
}

#[cfg(test)]
pub(super) mod tests;
