-- `seen`: the location's flags contain \Seen. SQLite derives it from `flags` on every write,
-- so no writer can forget it; VIRTUAL, so adding it rewrites no row. `flags` is compact
-- serde_json, where \Seen is stored as "\\Seen"; a flag is an IMAP atom and holds no `"`,
-- so the quoted needle matches only the whole element.
ALTER TABLE message_locations ADD COLUMN seen INTEGER
  GENERATED ALWAYS AS (instr(flags, '"\\Seen"') > 0) VIRTUAL;
-- Serves the unread count per folder (`folder_id = ? AND seen = 0`).
CREATE INDEX message_locations_folder_seen ON message_locations(folder_id, seen);

UPDATE meta SET value = '12' WHERE key = 'schema_version';
