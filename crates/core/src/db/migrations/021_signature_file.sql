-- A signature can come from a file that is read each time a mail is composed; NULL: the
-- stored text and HTML are used.
ALTER TABLE signatures ADD COLUMN file_path TEXT;

UPDATE meta SET value = '21' WHERE key = 'schema_version';
