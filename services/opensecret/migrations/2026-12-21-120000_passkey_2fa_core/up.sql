-- Passkey 2FA (Wave 1): WebAuthn credential metadata plus composite
-- password_passkey seed wraps. The cryptographic identity columns
-- (rp_id, credential_id, cose_alg, public_key_data) are committed to the
-- enclave AEAD auth_binding; label, transports, sign_count, backup flags and
-- timestamps are untrusted DB hints.
CREATE TABLE user_passkeys (
    id UUID PRIMARY KEY,
    project_id INTEGER NOT NULL,
    user_id UUID NOT NULL REFERENCES users(uuid) ON DELETE CASCADE,
    rp_id TEXT NOT NULL,
    credential_id BYTEA NOT NULL
        CHECK (octet_length(credential_id) BETWEEN 1 AND 1023),
    cose_alg TEXT NOT NULL,
    public_key_data BYTEA NOT NULL,
    sign_count BIGINT NOT NULL DEFAULT 0 CHECK (sign_count >= 0),
    transports TEXT[] NOT NULL DEFAULT '{}',
    backup_eligible BOOLEAN NOT NULL,
    backup_state BOOLEAN NOT NULL,
    label TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    last_used_at TIMESTAMPTZ
);

CREATE UNIQUE INDEX idx_user_passkeys_credential
    ON user_passkeys(project_id, rp_id, credential_id);

CREATE INDEX idx_user_passkeys_user_id
    ON user_passkeys(user_id);

CREATE TRIGGER update_user_passkeys_updated_at
BEFORE UPDATE ON user_passkeys
FOR EACH ROW EXECUTE FUNCTION update_updated_at_column();

ALTER TABLE user_seed_wrappings
    DROP CONSTRAINT IF EXISTS user_seed_wrappings_credential_kind_check;

ALTER TABLE user_seed_wrappings
    ADD CONSTRAINT user_seed_wrappings_credential_kind_check
    CHECK (credential_kind IN ('password', 'oauth', 'recovery', 'password_passkey'));
