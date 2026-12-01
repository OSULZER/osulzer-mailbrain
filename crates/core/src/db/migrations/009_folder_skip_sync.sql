-- Folders the sync must not store (Gmail's virtual views \Important and \Flagged: every mail
-- in them is also in another folder).
ALTER TABLE folders ADD COLUMN skip_sync INTEGER NOT NULL DEFAULT 0;

UPDATE meta SET value = '9' WHERE key = 'schema_version';
