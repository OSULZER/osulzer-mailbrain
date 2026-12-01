-- Indexes only: the status and index overview counts no longer scan whole tables.
-- The expression index serves `WHERE (clean_text IS NOT NULL) = ?` (exactly this expression).
CREATE INDEX messages_clean_state ON messages((clean_text IS NOT NULL));
CREATE INDEX attachments_state ON attachments(inline, status, message_id);
CREATE INDEX message_locations_message_folder ON message_locations(message_id, folder_id);

UPDATE meta SET value = '8' WHERE key = 'schema_version';
