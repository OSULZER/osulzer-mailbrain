-- The list order of list_emails: newest first, a missing date last, ties by id. The
-- expression is spelled exactly as in LIST_EMAILS_SQL, so the list walks this index and stops
-- after one page instead of sorting every match.
CREATE INDEX messages_list_order ON messages(COALESCE(date, -9223372036854775808), id);

UPDATE meta SET value = '13' WHERE key = 'schema_version';
