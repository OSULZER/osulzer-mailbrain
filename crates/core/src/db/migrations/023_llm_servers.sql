-- Several language model servers (name, URL, keyring entry), one server and model per task
-- (writing style, spam decision), the spam score threshold per mailbox and the list of the
-- latest ratings. The single endpoint of the meta table becomes "Server 1".
-- AUTOINCREMENT: an id (and with it the keyring name llm-server-<id>) is never given out twice.
CREATE TABLE llm_servers (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL UNIQUE COLLATE NOCASE,
  base_url TEXT NOT NULL,
  key_ref TEXT NOT NULL UNIQUE,
  created_at INTEGER NOT NULL
);

CREATE TABLE llm_tasks (
  task TEXT PRIMARY KEY CHECK (task IN ('style','spam')),
  server_id INTEGER NOT NULL REFERENCES llm_servers(id) ON DELETE RESTRICT,
  model TEXT NOT NULL,
  no_thinking INTEGER NOT NULL DEFAULT 0
);

ALTER TABLE accounts ADD COLUMN spam_threshold INTEGER NOT NULL DEFAULT 80
  CHECK (spam_threshold BETWEEN 50 AND 100);

CREATE TABLE spam_ratings (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  ts INTEGER NOT NULL,
  from_addr TEXT NOT NULL,
  subject TEXT,
  score INTEGER,
  moved INTEGER NOT NULL DEFAULT 0,
  reason TEXT NOT NULL DEFAULT ''
);
CREATE INDEX spam_ratings_account ON spam_ratings(account_id, id);

-- 'llm-endpoint' is the keyring name of the former single endpoint.
INSERT INTO llm_servers (name, base_url, key_ref, created_at)
  SELECT 'Server 1', value, 'llm-endpoint', CAST(strftime('%s', 'now') AS INTEGER)
  FROM meta WHERE key = 'llm.base_url' AND value <> '';

INSERT INTO llm_tasks (task, server_id, model, no_thinking)
  SELECT t.task, s.id, m.value,
         COALESCE((SELECT value = '1' FROM meta WHERE key = 'llm.no_thinking'), 0)
  FROM (SELECT 'style' AS task UNION ALL SELECT 'spam') t
  JOIN llm_servers s ON s.key_ref = 'llm-endpoint'
  JOIN meta m ON m.key = 'llm.model' AND m.value <> '';

DELETE FROM meta WHERE key IN ('llm.base_url', 'llm.model', 'llm.no_thinking');

UPDATE meta SET value = '23' WHERE key = 'schema_version';
