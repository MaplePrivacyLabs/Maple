-- Support conversations(id) ON DELETE CASCADE without scanning the full
-- (user_id, conversation_id) index. Strict equality FK lookups use this partial index.
CREATE INDEX CONCURRENTLY idx_user_embeddings_conversation_id
    ON user_embeddings(conversation_id)
    WHERE conversation_id IS NOT NULL;
