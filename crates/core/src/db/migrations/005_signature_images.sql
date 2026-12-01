-- Signature images sent as inline parts (multipart/related, cid: references).
-- Only adds a table (its UNIQUE constraint creates the index); no table rebuilds.

CREATE TABLE signature_images (
  id INTEGER PRIMARY KEY,
  signature_id INTEGER NOT NULL REFERENCES signatures(id) ON DELETE CASCADE,
  cid TEXT NOT NULL,
  content_type TEXT NOT NULL CHECK (content_type IN ('image/png','image/jpeg','image/gif')),
  data BLOB NOT NULL CHECK (length(data) <= 1048576),
  UNIQUE (signature_id, cid)
);

UPDATE meta SET value = '5' WHERE key = 'schema_version';
