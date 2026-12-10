-- AI spam filter: per account switch, the moves the filter made (to recognise a mail the user
-- took back) and the senders the filter must never judge again.
ALTER TABLE accounts ADD COLUMN spam_filter INTEGER NOT NULL DEFAULT 0;

CREATE TABLE spam_moves (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  message_id_header TEXT,
  from_addr TEXT NOT NULL,
  ts INTEGER NOT NULL,
  activity_id INTEGER,
  taken_back INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX spam_moves_header ON spam_moves(account_id, message_id_header);

CREATE TABLE spam_known_senders (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  addr TEXT NOT NULL,
  PRIMARY KEY (account_id, addr)
);

-- The spam folder can be chosen like the other role folders: widen the role check.
CREATE TABLE folder_role_overrides_new (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  role TEXT NOT NULL CHECK (role IN ('sent','drafts','trash','archive','junk')),
  folder_path TEXT NOT NULL,
  PRIMARY KEY (account_id, role)
);
INSERT INTO folder_role_overrides_new SELECT account_id, role, folder_path FROM folder_role_overrides;
DROP TABLE folder_role_overrides;
ALTER TABLE folder_role_overrides_new RENAME TO folder_role_overrides;

UPDATE meta SET value = '22' WHERE key = 'schema_version';
