-- Support users(uuid) ON DELETE CASCADE without sequential scans on tool_calls.
CREATE INDEX CONCURRENTLY idx_tool_calls_user_id ON tool_calls(user_id);
