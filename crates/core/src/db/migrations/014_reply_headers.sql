-- The parent headers a reply needs for References (RFC 5322 3.6.4), as space-separated
-- <id> tokens, at most 20 (mail::refs). NULL: not known (stored before this version) or
-- absent; a reply then references the parent alone, as before.
ALTER TABLE messages ADD COLUMN in_reply_to_header TEXT;
ALTER TABLE messages ADD COLUMN references_header TEXT;

UPDATE meta SET value = '14' WHERE key = 'schema_version';
