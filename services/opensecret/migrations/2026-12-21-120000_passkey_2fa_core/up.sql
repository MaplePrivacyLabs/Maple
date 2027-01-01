-- Keep DDL lock waits bounded so concurrent traffic is never queued behind a
-- stuck metadata lock.
SET LOCAL lock_timeout = '5s';

-- Passkey 2FA (Wave 1): WebAuthn credential metadata plus composite
-- password_passkey seed wraps. The cryptographic identity columns
-- (rp_id, credential_id, cose_alg, public_key_data) are committed to
-- the enclave AEAD auth_binding; label, transports, sign_count, backup flags
-- and timestamps are untrusted DB hints. CHECK constraints bound every
-- variable-length column so oversized or malformed rows are rejected on
-- write; the bounded readers enforce the same bounds on read.
CREATE TABLE user_passkeys (
    id UUID PRIMARY KEY,
    project_id INTEGER NOT NULL REFERENCES org_projects(id) ON DELETE CASCADE,
    user_id UUID NOT NULL REFERENCES users(uuid) ON DELETE CASCADE,
    -- Relying Party IDs are DNS names; a printable DNS name is at most 253
    -- characters.
    rp_id TEXT NOT NULL CHECK (char_length(rp_id) BETWEEN 1 AND 253),
    -- WebAuthn level 3 credential IDs are at most 1023 bytes and never empty.
    credential_id BYTEA NOT NULL
        CHECK (octet_length(credential_id) BETWEEN 1 AND 1023),
    -- Canonical algorithm names written by cose_algorithm_name.
    cose_alg TEXT NOT NULL CHECK (cose_alg IN ('es384', 'es256', 'rs256')),
    -- Largest canonical_public_key_bytes encoding: 24-byte domain tag,
    -- 5-byte algorithm name, 4096-bit (512-byte) RSA modulus, 3-byte
    -- exponent, plus a 5-byte CanonicalBytes header per field.
    public_key_data BYTEA NOT NULL
        CHECK (octet_length(public_key_data) BETWEEN 1 AND 564),
    sign_count BIGINT NOT NULL DEFAULT 0
        CHECK (sign_count BETWEEN 0 AND 4294967295),
    -- The server stores only the known AuthenticatorTransport names,
    -- deduplicated (at most six).
    transports TEXT[] NOT NULL DEFAULT '{}'
        CHECK (cardinality(transports) <= 6
               AND transports <@ ARRAY['usb', 'nfc', 'ble', 'internal', 'test', 'hybrid']),
    backup_eligible BOOLEAN NOT NULL,
    -- WebAuthn forbids BS without BE; webauthn-rs-core rejects such
    -- assertions, so storage must never hold the combination either.
    backup_state BOOLEAN NOT NULL
        CONSTRAINT user_passkeys_backup_state_requires_eligible
            CHECK (backup_eligible OR NOT backup_state),
    label TEXT NOT NULL CHECK (char_length(label) BETWEEN 1 AND 64),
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
    CHECK (credential_kind IN ('password', 'oauth', 'recovery', 'password_passkey'))
    NOT VALID;
