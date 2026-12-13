-- Support users(uuid) ON DELETE CASCADE without sequential scans on agent_schedule_runs.
CREATE INDEX CONCURRENTLY idx_agent_schedule_runs_user_id ON agent_schedule_runs(user_id);
