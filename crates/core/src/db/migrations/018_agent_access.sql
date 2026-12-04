-- Permission level per agent and mailbox (0 = no row). Cascades with either side.
CREATE TABLE client_account_access (
  client_id INTEGER NOT NULL REFERENCES mcp_clients(id) ON DELETE CASCADE,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  level INTEGER NOT NULL CHECK (level BETWEEN 1 AND 3),
  PRIMARY KEY (client_id, account_id)
);
CREATE INDEX client_account_access_account ON client_account_access(account_id);

-- Backfill: every live agent gets each mailbox at that mailbox's current level.
INSERT INTO client_account_access (client_id, account_id, level)
  SELECT c.id, a.id, a.permission_level FROM mcp_clients c CROSS JOIN accounts a
  WHERE c.revoked_at IS NULL;

UPDATE meta SET value = '18' WHERE key = 'schema_version';
