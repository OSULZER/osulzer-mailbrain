CREATE TABLE accounts (
  id INTEGER PRIMARY KEY,
  address TEXT NOT NULL UNIQUE,
  imap_host TEXT NOT NULL,
  imap_port INTEGER NOT NULL,
  imap_security TEXT NOT NULL CHECK (imap_security IN ('tls','plain')),
  username TEXT NOT NULL,
  auth_type TEXT NOT NULL DEFAULT 'password',
  permission_level INTEGER NOT NULL DEFAULT 1 CHECK (permission_level BETWEEN 1 AND 3),
  sync_state TEXT NOT NULL DEFAULT 'idle'
    CHECK (sync_state IN ('idle','syncing','error','auth_failed')),
  last_sync_at INTEGER,
  last_error TEXT,
  created_at INTEGER NOT NULL
);
CREATE TABLE folders (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  path TEXT NOT NULL,
  role TEXT CHECK (role IN ('inbox','sent','drafts','trash','junk','archive')),
  uidvalidity INTEGER,
  highestmodseq INTEGER,
  total INTEGER NOT NULL DEFAULT 0,
  UNIQUE (account_id, path)
);
CREATE TABLE messages (
  id INTEGER PRIMARY KEY,
  message_key TEXT NOT NULL UNIQUE,
  message_id_header TEXT,
  from_addr TEXT, from_name TEXT,
  to_json TEXT NOT NULL DEFAULT '[]',
  cc_json TEXT NOT NULL DEFAULT '[]',
  subject TEXT,
  date INTEGER,
  body_text TEXT,
  content_hash TEXT,
  created_at INTEGER NOT NULL
);
CREATE INDEX messages_date ON messages(date DESC);
CREATE TABLE message_locations (
  id INTEGER PRIMARY KEY,
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  folder_id INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
  uid INTEGER NOT NULL,
  flags TEXT NOT NULL DEFAULT '[]',
  text_parts TEXT NOT NULL DEFAULT '[]',
  UNIQUE (folder_id, uid)
);
CREATE INDEX message_locations_message ON message_locations(message_id);
CREATE TABLE index_queue (
  id INTEGER PRIMARY KEY,
  object_type TEXT NOT NULL,
  object_id INTEGER NOT NULL,
  stage TEXT NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0,
  last_error TEXT,
  next_attempt_at INTEGER NOT NULL DEFAULT 0,
  UNIQUE (object_type, object_id, stage)
);
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
INSERT INTO meta (key, value) VALUES ('schema_version', '1');
