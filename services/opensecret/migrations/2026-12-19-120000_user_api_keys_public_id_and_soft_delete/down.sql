-- Warning: never run down.sql in production once keys are live, as re-running
-- up.sql generates fresh public_ids and orphans billing history.
DELETE FROM user_api_keys WHERE revoked_at IS NOT NULL;

ALTER TABLE user_api_keys
    DROP CONSTRAINT IF EXISTS user_api_keys_revoked_key_hash_check;

DROP INDEX IF EXISTS uq_user_api_keys_active_user_name;

ALTER TABLE user_api_keys
    ADD CONSTRAINT user_api_keys_user_id_name_key UNIQUE (user_id, name);

ALTER TABLE user_api_keys
    DROP CONSTRAINT IF EXISTS user_api_keys_public_id_key;

ALTER TABLE user_api_keys
    ALTER COLUMN key_hash SET NOT NULL;

ALTER TABLE user_api_keys
    DROP COLUMN IF EXISTS revoked_at,
    DROP COLUMN IF EXISTS public_id;
