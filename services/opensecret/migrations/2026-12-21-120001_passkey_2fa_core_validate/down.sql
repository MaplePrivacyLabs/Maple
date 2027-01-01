-- Disposable-test-only rollback marker. PostgreSQL does not un-validate an
-- already validated CHECK constraint in place, and re-running VALIDATE
-- CONSTRAINT in up.sql is idempotent.
SELECT 1;
