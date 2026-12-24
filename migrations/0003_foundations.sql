-- Phase A safety foundations (v1.8 plan rev. 2, approved 2026-12-24).
-- Schema v3 migrates v2 in place: store control/generation, per-session
-- locator/policy epoch/quality, per-message source position/body hash/record
-- key/search parts, quarantine for withheld sessions, and the rebuilt
-- messages_fts (v1.7 tokenizer plus an identifier-parts column, C10 as amended).

CREATE TABLE store_control (
    id            INTEGER PRIMARY KEY CHECK (id = 1),
    store_id      TEXT    NOT NULL,
    generation    INTEGER NOT NULL DEFAULT 0 CHECK (generation >= 0),
    pending_check INTEGER NOT NULL DEFAULT 0 CHECK (pending_check IN (0, 1))
) STRICT;
INSERT INTO store_control (id, store_id, generation, pending_check)
VALUES (1, hex(randomblob(16)), 0, 0);

ALTER TABLE sessions ADD COLUMN locator TEXT;
ALTER TABLE sessions ADD COLUMN policy_epoch TEXT NOT NULL DEFAULT '';
ALTER TABLE sessions ADD COLUMN quality TEXT NOT NULL DEFAULT 'complete'
    CHECK (quality IN ('complete', 'partial', 'blocked'));
CREATE INDEX sessions_by_quality ON sessions (quality, policy_epoch);

ALTER TABLE messages ADD COLUMN search_parts TEXT NOT NULL DEFAULT '';
ALTER TABLE messages ADD COLUMN source_line INTEGER;
ALTER TABLE messages ADD COLUMN source_block INTEGER;
ALTER TABLE messages ADD COLUMN body_hash TEXT;
ALTER TABLE messages ADD COLUMN record_key TEXT;
CREATE UNIQUE INDEX messages_by_record_key ON messages (session_id, record_key);

-- Parts for rows stored before this migration: underscores become token
-- boundaries. CamelCase parts appear when a session is next reloaded.
UPDATE messages SET search_parts = replace(content, '_', ' ');

CREATE TABLE quarantine (
    id                  INTEGER PRIMARY KEY,
    tool                TEXT    NOT NULL,
    session_external_id TEXT,
    locator             TEXT,
    category            TEXT    NOT NULL
                        CHECK (category IN ('incomplete', 'changed', 'unreadable', 'limit', 'policy')),
    detail              TEXT    NOT NULL,
    epoch               TEXT    NOT NULL DEFAULT '',
    source_line         INTEGER,
    attempts            INTEGER NOT NULL DEFAULT 1 CHECK (attempts >= 1),
    first_seen_at       INTEGER NOT NULL,
    last_seen_at        INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX quarantine_by_session_category
    ON quarantine (tool, session_external_id, category);
CREATE INDEX quarantine_by_tool ON quarantine (tool);

-- Rebuild messages_fts with the v1.7 tokenizer and a search_parts column. The parts
-- column is a real messages column, so rebuild/integrity-check stay honest.
DROP TRIGGER messages_fts_insert;
DROP TRIGGER messages_fts_delete;
DROP TRIGGER messages_fts_update;
DROP TABLE messages_fts;
CREATE VIRTUAL TABLE messages_fts USING fts5 (
    content,
    search_parts,
    content = 'messages',
    content_rowid = 'id',
    tokenize = 'unicode61 remove_diacritics 0 tokenchars ''_'''
);
CREATE TRIGGER messages_fts_insert AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts (rowid, content, search_parts)
    VALUES (new.id, new.content, new.search_parts);
END;
CREATE TRIGGER messages_fts_delete AFTER DELETE ON messages BEGIN
    INSERT INTO messages_fts (messages_fts, rowid, content, search_parts)
    VALUES ('delete', old.id, old.content, old.search_parts);
END;
CREATE TRIGGER messages_fts_update AFTER UPDATE OF content, search_parts ON messages BEGIN
    INSERT INTO messages_fts (messages_fts, rowid, content, search_parts)
    VALUES ('delete', old.id, old.content, old.search_parts);
    INSERT INTO messages_fts (rowid, content, search_parts)
    VALUES (new.id, new.content, new.search_parts);
END;
INSERT INTO messages_fts (messages_fts) VALUES ('rebuild');
INSERT INTO messages_fts (messages_fts, rank) VALUES ('secure-delete', 1);
