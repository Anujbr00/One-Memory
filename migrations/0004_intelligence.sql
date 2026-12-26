-- Missing settings always mean off. Never carry an opt-in to a recreated project.
CREATE TABLE project_intelligence (
    project_id INTEGER PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    mode TEXT NOT NULL CHECK(mode IN ('local','review'))
) STRICT;

-- Only exact snapshots can retain generated text, including its FTS entry.
CREATE TRIGGER invalidate_session_summary AFTER UPDATE OF content_hash, policy_epoch, project_id, quality ON sessions
WHEN old.content_hash IS NOT new.content_hash OR old.policy_epoch IS NOT new.policy_epoch
 OR old.project_id IS NOT new.project_id OR new.quality <> 'complete'
BEGIN
    DELETE FROM session_summaries WHERE session_id = new.id;
END;

-- The content hash intentionally omits rewind flags. A visibility-only
-- change must still invalidate an earlier extract or provider response.
CREATE TRIGGER invalidate_rewound_summary AFTER UPDATE OF undone ON messages
WHEN old.undone <> new.undone
BEGIN
    DELETE FROM session_summaries WHERE session_id = new.session_id;
END;
