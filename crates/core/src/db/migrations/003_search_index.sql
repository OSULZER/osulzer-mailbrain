CREATE TABLE threads (id INTEGER PRIMARY KEY, subject_norm TEXT NOT NULL, last_date INTEGER);
CREATE INDEX threads_subject ON threads(subject_norm);
CREATE TABLE thread_participants (
  thread_id INTEGER NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
  addr TEXT NOT NULL, PRIMARY KEY (thread_id, addr)) WITHOUT ROWID;

ALTER TABLE messages ADD COLUMN clean_text TEXT;
ALTER TABLE messages ADD COLUMN thread_id INTEGER REFERENCES threads(id) ON DELETE SET NULL;
CREATE INDEX messages_thread ON messages(thread_id);
CREATE INDEX messages_content_hash ON messages(content_hash);
CREATE INDEX messages_created ON messages(created_at);

-- AUTOINCREMENT: a chunk id is never reused, so a pending vector tombstone cannot hit a new chunk.
CREATE TABLE chunks (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  seq INTEGER NOT NULL, context TEXT NOT NULL, text TEXT NOT NULL,
  UNIQUE (message_id, seq));
CREATE VIRTUAL TABLE chunks_fts USING fts5(context, text, content='chunks', content_rowid='id',
  tokenize='unicode61 remove_diacritics 2');
CREATE TRIGGER chunks_ai AFTER INSERT ON chunks BEGIN
  INSERT INTO chunks_fts(rowid, context, text) VALUES (new.id, new.context, new.text);
END;
CREATE TRIGGER chunks_ad AFTER DELETE ON chunks BEGIN
  INSERT INTO chunks_fts(chunks_fts, rowid, context, text) VALUES ('delete', old.id, old.context, old.text);
END;
CREATE TRIGGER chunks_au AFTER UPDATE ON chunks BEGIN
  INSERT INTO chunks_fts(chunks_fts, rowid, context, text) VALUES ('delete', old.id, old.context, old.text);
  INSERT INTO chunks_fts(rowid, context, text) VALUES (new.id, new.context, new.text);
END;
CREATE TABLE vector_tombstones (chunk_id INTEGER PRIMARY KEY);
CREATE TRIGGER chunks_tomb AFTER DELETE ON chunks BEGIN
  INSERT OR IGNORE INTO vector_tombstones VALUES (old.id);
END;

CREATE TABLE activity_log (
  id INTEGER PRIMARY KEY, ts INTEGER NOT NULL, client_id INTEGER, client_name TEXT NOT NULL,
  tool TEXT NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('read','write')),
  account_id INTEGER, message_id INTEGER, params_json TEXT NOT NULL,
  ok INTEGER NOT NULL, result TEXT NOT NULL, undo_json TEXT);
CREATE TRIGGER activity_log_no_update BEFORE UPDATE ON activity_log BEGIN
  SELECT RAISE(ABORT, 'activity_log is append-only');
END;
CREATE TRIGGER activity_log_no_delete BEFORE DELETE ON activity_log BEGIN
  SELECT RAISE(ABORT, 'activity_log is append-only');
END;
CREATE TABLE mcp_clients (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, token_hash TEXT NOT NULL UNIQUE,
  created_at INTEGER NOT NULL, last_used_at INTEGER, revoked_at INTEGER);

ALTER TABLE index_queue ADD COLUMN priority INTEGER NOT NULL DEFAULT 0;
CREATE INDEX index_queue_due ON index_queue(stage, priority DESC, id DESC);
-- backfill: every message that already has its text, never needs one, or whose text failed
-- for good (attempts >= queue::MAX_ATTEMPTS = 5; header-only chunk) enters the index stage
INSERT OR IGNORE INTO index_queue (object_type, object_id, stage, priority)
  SELECT 'message', m.id, 'index', COALESCE(m.date, 0) FROM messages m
  WHERE m.body_text IS NOT NULL
     OR NOT EXISTS (SELECT 1 FROM index_queue q WHERE q.object_type='message' AND q.object_id=m.id
                    AND q.stage='text' AND q.attempts < 5);
-- id high-water marks: message and thread ids are never reused (see db::next_id)
INSERT OR REPLACE INTO meta (key, value)
  SELECT 'messages_last_id', CAST(COALESCE(MAX(id), 0) AS TEXT) FROM messages;
INSERT OR REPLACE INTO meta (key, value)
  SELECT 'threads_last_id', CAST(COALESCE(MAX(id), 0) AS TEXT) FROM threads;
UPDATE meta SET value = '3' WHERE key = 'schema_version';
