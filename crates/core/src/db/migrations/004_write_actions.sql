-- Stage 3: write actions. Only adds columns, tables and indexes (no table rebuilds).

ALTER TABLE accounts ADD COLUMN smtp_host TEXT;
ALTER TABLE accounts ADD COLUMN smtp_port INTEGER;
ALTER TABLE accounts ADD COLUMN smtp_security TEXT
  CHECK (smtp_security IN ('tls','starttls','plain'));
ALTER TABLE accounts ADD COLUMN display_name TEXT;

CREATE TABLE signatures (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  text TEXT NOT NULL,
  html TEXT,
  is_default INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL
);
CREATE INDEX signatures_account ON signatures(account_id);
CREATE UNIQUE INDEX signatures_one_default ON signatures(account_id) WHERE is_default = 1;

CREATE TABLE allowed_recipients (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  entry TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  UNIQUE (account_id, entry)
);

-- AUTOINCREMENT: draft ids are handed to agents and never reused.
CREATE TABLE drafts (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  folder_id INTEGER REFERENCES folders(id) ON DELETE SET NULL,
  uid INTEGER,
  message_id_header TEXT NOT NULL,
  to_json TEXT NOT NULL,
  cc_json TEXT NOT NULL,
  bcc_json TEXT NOT NULL,
  subject TEXT NOT NULL,
  text TEXT NOT NULL,
  signature_id INTEGER,
  in_reply_to INTEGER,
  created_at INTEGER NOT NULL,
  sent_at INTEGER
);
CREATE INDEX drafts_account ON drafts(account_id);

-- 1 when the sync derived folders.role from the folder name (no special-use flag).
ALTER TABLE folders ADD COLUMN role_by_name INTEGER NOT NULL DEFAULT 0;

-- The user's choice of folder per role; by path, so a sync that recreates the folder row
-- keeps it. Applied when looking up a role folder, never written into folders.role.
CREATE TABLE folder_role_overrides (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  role TEXT NOT NULL CHECK (role IN ('sent','drafts','trash','archive')),
  folder_path TEXT NOT NULL,
  PRIMARY KEY (account_id, role)
);

-- Undo rows (tool 'undo') carry {"undo_of": <activity id>} in params_json; the activity list
-- looks them up per row.
-- Guarded so rows with truncated (invalid) params JSON never raise, whatever the evaluation order.
CREATE INDEX activity_undo_of ON activity_log (
  CASE WHEN tool = 'undo' AND json_valid(params_json)
       THEN json_extract(params_json, '$.undo_of') END)
  WHERE tool = 'undo';

UPDATE meta SET value = '4' WHERE key = 'schema_version';
