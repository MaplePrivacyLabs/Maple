-- A reversible operator hold blocks existing credentials without deleting the
-- account or its incident evidence. NULL preserves the existing behavior.
ALTER TABLE users ADD COLUMN account_held_at TIMESTAMPTZ;
