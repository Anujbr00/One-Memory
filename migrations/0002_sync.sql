-- Incremental loads, redaction versions, undone messages and forget.

-- What was last loaded (files, adapter and redaction rules), and the rules the
-- stored text has been through.
ALTER TABLE sessions ADD COLUMN fingerprint TEXT;
ALTER TABLE sessions ADD COLUMN redaction_version TEXT;

-- The tool's own id for each message, and whether the tool has since dropped it
-- (a rewind, say). Such messages are kept.
ALTER TABLE messages ADD COLUMN external_id TEXT;
ALTER TABLE messages ADD COLUMN undone INTEGER NOT NULL DEFAULT 0 CHECK (undone IN (0, 1));

CREATE UNIQUE INDEX messages_by_external_id ON messages (session_id, external_id);
-- Finds copies of a message in forked sessions.
CREATE INDEX messages_shared ON messages (external_id);

-- What `forget` removed: hashes of ids, never text.
CREATE TABLE tombstones (
    hash         TEXT    PRIMARY KEY,
    forgotten_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- Re-index only when the text changes.
DROP TRIGGER messages_fts_update;
CREATE TRIGGER messages_fts_update AFTER UPDATE OF content ON messages BEGIN
    INSERT INTO messages_fts (messages_fts, rowid, content) VALUES ('delete', old.id, old.content);
    INSERT INTO messages_fts (rowid, content) VALUES (new.id, new.content);
END;

-- Take deleted words out of the search indexes at once, not at a later merge.
INSERT INTO messages_fts (messages_fts, rank) VALUES ('secure-delete', 1);
INSERT INTO memory_fts (memory_fts, rank) VALUES ('secure-delete', 1);
