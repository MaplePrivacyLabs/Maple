-- Add non-secret public_id for billing attribution and soft-delete (revoked_at)
-- so historical key names stay readable inside the enclave while destroying
-- revoked key hashes and allowing immediate reuse of deleted key names.
ALTER TABLE user_api_keys
    ADD COLUMN public_id UUID NOT NULL DEFAULT gen_random_uuid(),
    ADD COLUMN revoked_at TIMESTAMP WITH TIME ZONE;

ALTER TABLE user_api_keys
    ALTER COLUMN key_hash DROP NOT NULL;

ALTER TABLE user_api_keys
    ADD CONSTRAINT user_api_keys_public_id_key UNIQUE (public_id);

ALTER TABLE user_api_keys
    DROP CONSTRAINT user_api_keys_user_id_name_key;

CREATE UNIQUE INDEX uq_user_api_keys_active_user_name
    ON user_api_keys (user_id, name)
    WHERE revoked_at IS NULL;

ALTER TABLE user_api_keys
    ADD CONSTRAINT user_api_keys_revoked_key_hash_check
    CHECK (
        (revoked_at IS NULL AND key_hash IS NOT NULL)
        OR (revoked_at IS NOT NULL AND key_hash IS NULL)
    );
