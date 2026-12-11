-- Support users(uuid) ON DELETE CASCADE without sequential scans on reasoning_items.
CREATE INDEX CONCURRENTLY idx_reasoning_items_user_id ON reasoning_items(user_id);
