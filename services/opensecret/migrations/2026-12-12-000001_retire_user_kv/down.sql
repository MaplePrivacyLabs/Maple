-- Restore the schema, including the cascading user foreign key. Deleted rows
-- cannot be recovered by this migration.
SET LOCAL lock_timeout = '2s';
CREATE TABLE public.user_kv (
    id BIGSERIAL PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES public.users(uuid) ON DELETE CASCADE,
    key_enc BYTEA NOT NULL,
    value_enc BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (user_id, key_enc)
);

CREATE INDEX idx_user_kv_user_id ON public.user_kv(user_id);
CREATE INDEX idx_user_kv_user_id_key_enc ON public.user_kv(user_id, key_enc);

CREATE FUNCTION public.update_user_kv_updated_at()
RETURNS TRIGGER AS $$
BEGIN
    NEW.updated_at = CURRENT_TIMESTAMP;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER trigger_update_user_kv_updated_at
BEFORE UPDATE ON public.user_kv
FOR EACH ROW
EXECUTE FUNCTION public.update_user_kv_updated_at();
