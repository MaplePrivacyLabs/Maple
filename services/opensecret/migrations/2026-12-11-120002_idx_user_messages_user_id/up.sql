-- Support users(uuid) ON DELETE CASCADE without sequential scans on user_messages.
CREATE INDEX CONCURRENTLY idx_user_messages_user_id ON user_messages(user_id);
