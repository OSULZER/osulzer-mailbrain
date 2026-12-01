-- The language a draft was composed in (its quote line, forward header); NULL = drafts from before.
ALTER TABLE drafts ADD COLUMN mail_language TEXT;

UPDATE meta SET value = '17' WHERE key = 'schema_version';
