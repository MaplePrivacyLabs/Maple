-- Refusing to roll back once anyone has enrolled. Dropping user_passkeys and
-- removing password_passkey wraps would strand users whose standalone
-- `password` wrap was already replaced by the composite wrap: no
-- password-side wrap would remain and the seed would be unrecoverable.
-- The rollback below is only safe while nothing has enrolled yet.
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM user_passkeys) THEN
        RAISE EXCEPTION
            'cannot roll back passkey_2fa_core: user_passkeys contains rows; the migration is one-way once a passkey is enrolled';
    END IF;
    IF EXISTS (SELECT 1 FROM user_seed_wrappings WHERE credential_kind = 'password_passkey') THEN
        RAISE EXCEPTION
            'cannot roll back passkey_2fa_core: password_passkey seed wraps exist; removing them would strand enrolled users';
    END IF;
END $$;

DROP TRIGGER IF EXISTS update_user_passkeys_updated_at ON user_passkeys;
DROP TABLE IF EXISTS user_passkeys;

ALTER TABLE user_seed_wrappings
    DROP CONSTRAINT IF EXISTS user_seed_wrappings_credential_kind_check;

ALTER TABLE user_seed_wrappings
    ADD CONSTRAINT user_seed_wrappings_credential_kind_check
    CHECK (credential_kind IN ('password', 'oauth', 'recovery'));
