-- Attachments: metadata and extracted text per attachment part, chunks per attachment.
-- AUTOINCREMENT: an attachment id is never reused (no stale queue, vector or cache entries).
CREATE TABLE attachments (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  part TEXT NOT NULL,
  filename TEXT,
  mime_type TEXT NOT NULL,
  encoding TEXT,
  charset TEXT,
  size INTEGER NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('pending','done','failed','skipped_type','skipped_size')),
  content_hash TEXT,
  text TEXT,
  extracted_at INTEGER,
  -- 1: an image shown inside the mail (image/* without Content-Disposition: attachment);
  -- kept, but not counted or listed as an attachment.
  inline INTEGER NOT NULL DEFAULT 0,
  UNIQUE (message_id, part));
CREATE INDEX attachments_content_hash ON attachments(content_hash);
CREATE TRIGGER attachments_ad AFTER DELETE ON attachments BEGIN
  DELETE FROM index_queue WHERE object_type = 'attachment' AND object_id = old.id;
END;

-- Rebuild chunks with attachment_id. Ids, the AUTOINCREMENT high-water mark and the FTS rows
-- (external content, matched by table name and rowid) are kept. DROP TABLE's implicit delete
-- fires no triggers, so no vector tombstones appear.
CREATE TABLE chunks_new (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  attachment_id INTEGER REFERENCES attachments(id) ON DELETE CASCADE,
  seq INTEGER NOT NULL, context TEXT NOT NULL, text TEXT NOT NULL);
INSERT INTO chunks_new (id, message_id, attachment_id, seq, context, text)
  SELECT id, message_id, NULL, seq, context, text FROM chunks;
DELETE FROM sqlite_sequence WHERE name = 'chunks_new';
INSERT INTO sqlite_sequence (name, seq)
  SELECT 'chunks_new', seq FROM sqlite_sequence WHERE name = 'chunks';
DROP TABLE chunks;
ALTER TABLE chunks_new RENAME TO chunks;
CREATE UNIQUE INDEX chunks_body_seq ON chunks(message_id, seq) WHERE attachment_id IS NULL;
CREATE UNIQUE INDEX chunks_attachment_seq ON chunks(attachment_id, seq) WHERE attachment_id IS NOT NULL;
-- The partial index above cannot serve `WHERE message_id = ?` (FK cascade on message delete).
CREATE INDEX chunks_message ON chunks(message_id);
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
CREATE TRIGGER chunks_tomb AFTER DELETE ON chunks BEGIN
  INSERT OR IGNORE INTO vector_tombstones VALUES (old.id);
END;

-- next local UID whose structure (BODYSTRUCTURE) is still missing; NULL = nothing to do
ALTER TABLE folders ADD COLUMN structure_from INTEGER;
UPDATE folders SET structure_from = 1;

UPDATE meta SET value = '6' WHERE key = 'schema_version';
