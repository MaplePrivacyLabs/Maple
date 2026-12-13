-- Support users(uuid) ON DELETE CASCADE without sequential scans on tool_outputs.
CREATE INDEX CONCURRENTLY idx_tool_outputs_user_id ON tool_outputs(user_id);
