-- Automation: processed status per mail, standing instructions, forward drafts.

-- Global per mail (not per agent); a message delete removes the mark.
CREATE TABLE processed (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  note TEXT,
  client_name TEXT NOT NULL,
  processed_at INTEGER NOT NULL
);

-- Per-account instructions for agents (NULL = none); the general text lives in meta.
ALTER TABLE accounts ADD COLUMN instructions TEXT;
-- 1: mark_processed also sets the IMAP keyword $Bearbeitet on the server.
ALTER TABLE accounts ADD COLUMN processed_keyword INTEGER NOT NULL DEFAULT 0;

-- A draft saved for a forward remembers the original and whether to attach its files.
ALTER TABLE drafts ADD COLUMN forward_of INTEGER REFERENCES messages(id) ON DELETE SET NULL;
ALTER TABLE drafts ADD COLUMN forward_attachments INTEGER NOT NULL DEFAULT 0;
-- 1: the draft is a forward; it stays one after its original is deleted (forward_of NULL).
ALTER TABLE drafts ADD COLUMN is_forward INTEGER NOT NULL DEFAULT 0;

UPDATE meta SET value = '7' WHERE key = 'schema_version';
