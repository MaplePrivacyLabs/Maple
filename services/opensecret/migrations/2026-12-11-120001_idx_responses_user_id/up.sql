-- Support users(uuid) ON DELETE CASCADE without sequential scans on responses.
CREATE INDEX CONCURRENTLY idx_responses_user_id ON responses(user_id);
