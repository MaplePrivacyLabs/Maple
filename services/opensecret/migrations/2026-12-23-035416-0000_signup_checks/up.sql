-- Records the Turnstile signup verification outcome for new accounts created
-- in watch or block mode. Only the outcome is kept against the account, and
-- the row is removed when the account is deleted.
SET LOCAL lock_timeout = '5s';

CREATE TABLE signup_checks (
    user_id UUID PRIMARY KEY REFERENCES users(uuid) ON DELETE CASCADE,
    outcome TEXT NOT NULL CHECK (
        outcome IN ('passed', 'failed', 'missing', 'unavailable', 'exempt')
    )
);
