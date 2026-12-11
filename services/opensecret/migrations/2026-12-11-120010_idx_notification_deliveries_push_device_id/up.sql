-- Support push_devices(id) ON DELETE CASCADE without sequential scans on notification_deliveries.
CREATE INDEX CONCURRENTLY idx_notification_deliveries_push_device_id
    ON notification_deliveries(push_device_id);
