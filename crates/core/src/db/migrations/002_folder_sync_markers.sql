-- Sync markers live on the folder row, so they disappear with the folder (and its account).
ALTER TABLE folders ADD COLUMN synced_uidnext INTEGER;
ALTER TABLE folders ADD COLUMN backfill_done INTEGER NOT NULL DEFAULT 0;
-- The old meta markers were keyed by folder id, which SQLite reuses after deletes.
DELETE FROM meta WHERE key LIKE 'synced_uidnext:%' OR key LIKE 'backfill_done:%';
UPDATE meta SET value = '2' WHERE key = 'schema_version';
