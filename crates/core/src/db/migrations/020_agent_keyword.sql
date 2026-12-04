-- Optional IMAP keyword per mailbox, set on drafts and Sent copies that agents create.
ALTER TABLE accounts ADD COLUMN agent_keyword TEXT;
UPDATE meta SET value = '20' WHERE key = 'schema_version';
