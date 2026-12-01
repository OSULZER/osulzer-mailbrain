-- Language of the mail texts the app writes for an account; NULL = like the UI.
ALTER TABLE accounts ADD COLUMN mail_language TEXT;

UPDATE meta SET value = '16' WHERE key = 'schema_version';
