-- Durable enclave-key AEAD session and managed-host grant records.
-- Plaintext columns are lookup/cleanup hints only; authorization reads state
-- strictly from the authenticated ciphertext.
SET LOCAL lock_timeout = '5s';

ALTER TABLE users
    ADD COLUMN legacy_tokens_revoked_before BIGINT;

CREATE TABLE auth_sessions (
    session_id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(uuid) ON DELETE CASCADE,
    project_id INTEGER NOT NULL REFERENCES org_projects(id) ON DELETE CASCADE,
    category TEXT NOT NULL CHECK (category IN ('user', 'managed_work_host')),
    host_public_key TEXT CHECK (
        (category = 'user' AND host_public_key IS NULL)
        OR (
            category = 'managed_work_host'
            AND host_public_key IS NOT NULL
            AND octet_length(host_public_key) BETWEEN 64 AND 8192
        )
    ),
    revision BIGINT NOT NULL CHECK (revision >= 0),
    active_refresh_jti UUID NOT NULL,
    expires_at BIGINT NOT NULL,
    revoked_at BIGINT,
    ciphertext BYTEA NOT NULL CHECK (octet_length(ciphertext) <= 16384),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX auth_sessions_user_active
    ON auth_sessions (user_id, category)
    WHERE revoked_at IS NULL;

CREATE INDEX auth_sessions_user_updated_created
    ON auth_sessions (user_id, updated_at DESC, created_at DESC);

CREATE INDEX auth_sessions_project_id
    ON auth_sessions (project_id);

CREATE INDEX auth_sessions_expires_at
    ON auth_sessions (expires_at);

CREATE INDEX auth_sessions_user_host_key
    ON auth_sessions (user_id, host_public_key)
    WHERE host_public_key IS NOT NULL;

CREATE INDEX auth_sessions_host_key_global
    ON auth_sessions (host_public_key)
    WHERE host_public_key IS NOT NULL;
