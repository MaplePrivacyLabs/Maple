DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM users WHERE account_held_at IS NOT NULL) THEN
        RAISE EXCEPTION 'cannot remove account holds while accounts are held';
    END IF;
END;
$$;

ALTER TABLE users DROP COLUMN account_held_at;
