# OpenSecret Account Deletion & Bounded Incident Cleanup

## Cascade architecture and index invariant

Deleting a row from `users` removes all account-owned data through PostgreSQL
`ON DELETE CASCADE` foreign keys across direct `user_id -> users(uuid)` child
tables and transitive child tables (for example, `conversations` ->
`conversation_summaries` / `user_embeddings`, and `push_devices` ->
`notification_deliveries`). `account_deletion_requests` intentionally omits a
foreign key to `users` so completion records survive account deletion.

PostgreSQL executes `ON DELETE CASCADE` referential-integrity triggers
`FOR EACH ROW`. Any foreign key in this cascade graph without a valid leading
index forces a full table (or full index) scan **for every deleted parent row**,
even when the deleted user owns zero child rows.

To prevent regressions:

- Every foreign key reachable from `DELETE FROM users` (direct or transitive)
  must have a valid, ready leading supporting index. Partial indexes are only
  sufficient when their sole predicate is `(<fk_col> IS NOT NULL)` on a
  single-column foreign key.
- This invariant is enforced in the disposable-database suite by
  `aead_db_tamper_tests::account_deletion_cascade_tests::db_users_cascade_foreign_keys_have_valid_leading_indexes`.

Billing mirror cleanup is a separate concern. Self-serve account deletion
(`confirm_account_deletion`) calls billing synchronously before deleting the
OpenSecret user; operator incident removals handle billing cleanup separately.

## Retiring the legacy key-value table

Migration `20261212000001` permanently removes `public.user_kv` and its
trigger function. Because OpenSecret startup does not run Diesel migrations
and the new image no longer references `public.user_kv`, **deploy and verify
the new enclave first**, then drop the table:

1. Roll out the new enclave to Dev and verify boot and smoke checks on all
   origins.
2. Confirm `20261212000001` is the only pending migration and run
   `diesel migration run` against Dev. Verify both objects are gone.
3. Leave Prod untouched until the Prod upgrade is deployed and verified on all
   origins, then repeat the migration and verification for Prod.

Upgrading first avoids any window where older origins fail destructive password
resets against a missing table, and keeps rollback clean if the new image fails
startup verification. Once all origins are on the new image, dropping the table
removes all legacy `user_kv` rows immediately. Normal account deletion uses the
user foreign-key cascade and does not query `user_kv`.

```sql
SELECT to_regclass('public.user_kv') IS NULL AS table_removed,
       to_regprocedure('public.update_user_kv_updated_at()') IS NULL AS function_removed;
```

A lock timeout or dependent object aborts the transaction. Resolve the cause
before retrying. If rolling back to an older image after running the drop,
revert this migration to restore destructive resets. The down migration
restores the empty schema, including the foreign key, indexes and trigger. It
cannot restore deleted rows.

## Applying the concurrent index migrations safely

OpenSecret service startup does **not** run Diesel schema migrations
(`src/migrations.rs` is separate application-data logic). Schema migrations
must be applied explicitly with `diesel migration run`.

Migrations `2026-12-11-120001_idx_responses_user_id` through
`2026-12-11-120010_idx_notification_deliveries_push_device_id` each set
`run_in_transaction = false` in `metadata.toml` and execute one
`CREATE INDEX CONCURRENTLY` statement (PostgreSQL wraps multi-statement simple
queries in an implicit transaction block, so each concurrent index must live in
its own migration):

- `CREATE INDEX CONCURRENTLY` acquires `SHARE UPDATE EXCLUSIVE` rather than
  `SHARE`, so normal reads and writes (`INSERT`, `UPDATE`, `DELETE`) continue
  without blocking while indexes build.
- `up.sql` intentionally omits `IF NOT EXISTS` so a failed concurrent build that
  leaves an `INVALID` index behind cannot silently mark the migration applied on
  retry.

### Pre-flight verification (read-only)

Before running `diesel migration run` against a deployed environment:

1. Verify the target database identity and current Diesel migration state:

   ```sql
   SELECT current_database(), current_user, current_setting('server_version');
   SELECT version, run_on FROM __diesel_schema_migrations ORDER BY version;
   ```

2. Confirm there are no existing invalid or unready indexes:

   ```sql
   SELECT c.relname AS index_name, t.relname AS table_name, i.indisvalid, i.indisready
   FROM pg_index i
   JOIN pg_class c ON c.oid = i.indexrelid
   JOIN pg_class t ON t.oid = i.indrelid
   JOIN pg_namespace n ON n.oid = t.relnamespace
   WHERE n.nspname = 'public'
     AND (NOT i.indisvalid OR NOT i.indisready);
   ```

3. Check for long-running transactions that could stall `CONCURRENTLY` while it
   waits for older snapshots to end:

   ```sql
   SELECT pid, state, now() - xact_start AS xact_age, wait_event_type, wait_event
   FROM pg_stat_activity
   WHERE xact_start IS NOT NULL
     AND now() - xact_start > interval '1 minute'
   ORDER BY xact_start;
   ```

### Post-flight verification and recovery

After `diesel migration run` completes:

1. Re-run the `__diesel_schema_migrations` query and verify all 10 versions
   (`20261211120001` through `20261211120010`) are recorded.
2. Re-run the `pg_index` validity query and confirm **0 rows** have
   `NOT indisvalid OR NOT indisready`.
3. If an index build was interrupted and left an `INVALID` index behind, drop
   only that invalid index before re-running `diesel migration run`:

   ```sql
   DROP INDEX CONCURRENTLY IF EXISTS <invalid_index_name>;
   ```

## Bounded incident procedure for multi-account removal

Do **not** delete a large or unbounded set of accounts in a single transaction.
Large single-transaction deletions accumulate row locks across many tables,
generate heavy WAL bursts, and risk hitting `statement_timeout` (rolling back
all progress).

Never record customer PII (emails, names, decrypted content) in tickets, issues,
or shared logs. Track work by aggregate counts and authorized internal scope.

### 1. Verify prerequisites (read-only)

1. Confirm the cascade FK index migrations are applied and valid (see the
   `pg_index` check above).
2. Confirm the exact authorized target count before making any change.

### 2. Stage the exact target UUIDs in the session

Load the authorized list of target `users.uuid` values into a session-local
temporary table so every chunk operates on a fixed, auditable set:

```sql
CREATE TEMP TABLE incident_delete_targets (
    uuid UUID PRIMARY KEY
);

-- Populate incident_delete_targets with the explicitly authorized UUIDs only.
-- Example: \copy incident_delete_targets (uuid) FROM '/path/to/authorized_uuids.txt'

-- Verify staged count vs currently existing accounts before deleting anything.
SELECT
    (SELECT count(*) FROM incident_delete_targets) AS staged_targets,
    (SELECT count(*) FROM users u JOIN incident_delete_targets t ON t.uuid = u.uuid) AS matching_users;
```

### 3. Delete in bounded transactions

Choose a small chunk size based on account history:

- **10–25 accounts per transaction** for empty or low-history abuse accounts.
- **1–5 accounts per transaction** for accounts with substantial conversation
  and message history.

Run each chunk in its own transaction with explicit `statement_timeout` and
`lock_timeout`, repeating until `deleted_in_chunk = 0`:

```sql
BEGIN;
SET LOCAL statement_timeout = '15s';
SET LOCAL lock_timeout = '5s';

WITH batch AS (
    SELECT u.uuid
    FROM users u
    JOIN incident_delete_targets t ON t.uuid = u.uuid
    ORDER BY u.id
    LIMIT 20
    FOR UPDATE OF u SKIP LOCKED
),
deleted AS (
    DELETE FROM users
    WHERE uuid IN (SELECT uuid FROM batch)
    RETURNING uuid
)
SELECT count(*) AS deleted_in_chunk FROM deleted;

COMMIT;
```

Notes:

- If a chunk hits `statement_timeout` or `lock_timeout`, that single chunk rolls
  back cleanly without losing prior committed chunks. Lower `LIMIT` (down to
  `1` for very large accounts) and retry after checking lock holders.
- `FOR UPDATE OF u SKIP LOCKED` avoids blocking behind an active request on one
  account while still removing the rest of the batch. Because locked rows are
  skipped, always check the final remaining count in Step 4 and re-run once
  contention clears.

### 4. Verify final count and cleanup

After `deleted_in_chunk = 0`, verify that zero target accounts remain in `users`
(and no rows were merely skipped due to transient locks):

```sql
SELECT count(*) AS remaining_target_users
FROM users u
JOIN incident_delete_targets t ON t.uuid = u.uuid;
```

If `remaining_target_users > 0`, wait for active locks on those rows to clear
and repeat Step 3 until `remaining_target_users = 0`.

Optionally spot-check zero remaining rows across the largest cascaded tables
for the target set:

```sql
SELECT
    (SELECT count(*) FROM conversations c JOIN incident_delete_targets t ON t.uuid = c.user_id) AS remaining_conversations,
    (SELECT count(*) FROM responses r JOIN incident_delete_targets t ON t.uuid = r.user_id) AS remaining_responses,
    (SELECT count(*) FROM user_messages m JOIN incident_delete_targets t ON t.uuid = m.user_id) AS remaining_user_messages,
    (SELECT count(*) FROM assistant_messages m JOIN incident_delete_targets t ON t.uuid = m.user_id) AS remaining_assistant_messages,
    (SELECT count(*) FROM reasoning_items r JOIN incident_delete_targets t ON t.uuid = r.user_id) AS remaining_reasoning_items;
```

All five counts must be `0`.
