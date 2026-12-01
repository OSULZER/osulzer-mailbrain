ALTER TABLE signatures ADD COLUMN source TEXT;
UPDATE meta SET value = '10' WHERE key = 'schema_version';
