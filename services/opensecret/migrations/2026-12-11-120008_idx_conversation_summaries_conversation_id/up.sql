-- Support conversations(id) ON DELETE CASCADE without scanning all summaries.
-- conversation_summaries_checkpoint_generation is partial (format_version = 1) and
-- cannot satisfy unconditional FK cascade lookups.
CREATE INDEX CONCURRENTLY idx_conversation_summaries_conversation_id
    ON conversation_summaries(conversation_id);
