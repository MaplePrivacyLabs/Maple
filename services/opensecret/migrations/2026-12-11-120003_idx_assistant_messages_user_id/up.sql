-- Support users(uuid) ON DELETE CASCADE without sequential scans on assistant_messages.
CREATE INDEX CONCURRENTLY idx_assistant_messages_user_id ON assistant_messages(user_id);
