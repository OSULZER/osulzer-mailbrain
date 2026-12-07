-- How drafts written by agents are stored on the server: unread (so mail clients show them in
-- bold and count them) and with an optional IMAP keyword (a tag in Thunderbird). Default: as
-- before, read and without a keyword.
ALTER TABLE accounts ADD COLUMN draft_unread INTEGER NOT NULL DEFAULT 0;
ALTER TABLE accounts ADD COLUMN draft_keyword TEXT;

UPDATE meta SET value = '20' WHERE key = 'schema_version';
