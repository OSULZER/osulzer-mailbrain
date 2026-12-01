-- Thread assignment counts every sender of the accounts' sent mail as an own address
-- (db::threads); this index turns that check into a lookup. The migration's hook then
-- rebuilds the threads, which an alias address had joined across unrelated conversations.
CREATE INDEX messages_from_lower ON messages(lower(trim(from_addr)));

UPDATE meta SET value = '15' WHERE key = 'schema_version';
