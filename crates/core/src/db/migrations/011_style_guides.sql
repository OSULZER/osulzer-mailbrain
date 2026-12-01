CREATE TABLE style_guides (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    register TEXT NOT NULL CHECK (register IN ('formal','personal')),
    text TEXT NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('agent','endpoint','manual')),
    model TEXT,
    sample_count INTEGER,
    generated_at INTEGER,
    edited_by_user INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (account_id, register)
);
UPDATE meta SET value = '11' WHERE key = 'schema_version';
