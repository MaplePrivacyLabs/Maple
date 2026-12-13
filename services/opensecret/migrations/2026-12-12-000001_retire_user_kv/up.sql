-- Run after upgrading and verifying all origins in the target environment.
-- Older images fail destructive password resets once this table is dropped.
-- This permanently removes the rows. Reverting recreates the empty schema only.
SET LOCAL lock_timeout = '2s';
DROP TABLE public.user_kv;
DROP FUNCTION public.update_user_kv_updated_at();
