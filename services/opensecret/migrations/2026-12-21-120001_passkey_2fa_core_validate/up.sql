-- Validate the NOT VALID check constraint outside a transaction so PostgreSQL
-- takes SHARE UPDATE EXCLUSIVE instead of ACCESS EXCLUSIVE, letting concurrent
-- reads and writes proceed unblocked. Re-running VALIDATE CONSTRAINT after it
-- already succeeded is an idempotent no-op.
ALTER TABLE user_seed_wrappings
    VALIDATE CONSTRAINT user_seed_wrappings_credential_kind_check;
