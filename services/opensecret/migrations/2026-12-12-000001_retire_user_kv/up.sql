-- Run immediately before upgrading each environment. Destructive password
-- resets on older images will fail until the new image takes over.
-- This permanently removes the rows. Reverting recreates the empty schema only.
SET LOCAL lock_timeout = '2s';
DROP TABLE public.user_kv;
DROP FUNCTION public.update_user_kv_updated_at();
