-- The processed mark per mail and mailbox: an agent sees only the marks of its granted mailboxes.
CREATE TABLE processed_by_account (
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  note TEXT,
  client_name TEXT NOT NULL,
  processed_at INTEGER NOT NULL,
  PRIMARY KEY (message_id, account_id)
);
CREATE INDEX processed_account ON processed_by_account(account_id);

-- Backfill: each existing mark goes to every mailbox the mail has a location in. A mark on a
-- mail without any location belongs to no mailbox and is dropped.
INSERT INTO processed_by_account (message_id, account_id, note, client_name, processed_at)
  SELECT DISTINCT p.message_id, f.account_id, p.note, p.client_name, p.processed_at
  FROM processed p
  JOIN message_locations l ON l.message_id = p.message_id
  JOIN folders f ON f.id = l.folder_id;

DROP TABLE processed;
ALTER TABLE processed_by_account RENAME TO processed;

UPDATE meta SET value = '19' WHERE key = 'schema_version';
