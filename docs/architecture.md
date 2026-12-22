# Architecture changes proposed before Stage 2

For review. **None of this is built.** Today there is a tool registry, config,
schema v1 and `init` / `status` / `tools`; no code reads a session.

## 1. Adapters

**Today** ([src/adapters/mod.rs](../src/adapters/mod.rs), lines 11–26): one
file in, all of its sessions out (`parse(primary) -> Vec<ParsedSession>`).

**Problems**
- OpenCode and Kilo keep every session in one database, so any change would
  re-parse all of them.
- A Codex thread can span files: `history_base` points into another rollout,
  and a revert writes a new file.
- A changed format can't be reported: there is no count of skipped records.
- The comment on lines 3–4 describes error and panic isolation by an "ingest
  loop" that doesn't exist yet.

**Proposed**
```rust
pub trait Adapter: Send + Sync {
    fn format(&self) -> &'static str;
    fn version(&self) -> u32;
    /// Sessions in these files, each with a cheap fingerprint. No message bodies.
    fn list(&self, files: &[PathBuf]) -> Result<Vec<SessionRef>>;
    /// One session, fully parsed.
    fn load(&self, session: &SessionRef) -> Result<Loaded>;
}
pub struct SessionRef { pub external_id: String, pub files: Vec<PathBuf>, pub fingerprint: String }
pub struct Loaded { pub session: ParsedSession, pub skipped_records: u32 }
```
- `list` gets all of a tool's matched files at once, so it can join them.
- The ingest loop wraps each call in `catch_unwind` and records a failed
  session; the others carry on.
- The ingest loop, not each adapter, drops images and base64 and keeps only the
  first and last 4 KB of a tool result.

## 2. Redaction

**Today:** none. [0001_init.sql](../migrations/0001_init.sql) line 5 says all
message text is redacted before it is written, but nothing enforces that.
`privacy.exclude_projects` is parsed and then ignored.

**Proposed**
- A `redact` module. The database's write methods accept only a `Redacted` type
  that the module alone can create, so a forgotten call fails to compile.
- Covers every stored text: messages, titles, agents' notes, summaries (models
  repeat secrets) and error strings in `sources.error`.
- Rules: provider and platform token formats, JWTs, private key blocks,
  `Authorization` headers, passwords in URLs, `KEY=` / `TOKEN=` / `PASSWORD=`
  assignments, and your own patterns from the config.
- Excluded projects are never ingested.
- Rules will improve, so rows record a `redaction_version` and old rows are
  redacted again in place. This works after source files are gone.
- Runs again before model calls and before export.
- Patterns will miss some secrets. `forget` (below) is the backstop.

This has to move from stage 3 into stage 2. Otherwise stage 2 writes raw
secrets to the database.

## 3. Deletion

**Today:** the schema keeps a session when its source row is removed, which is
intended (Claude Code prunes after 30 days). There is no way to delete on
purpose, and once scanning exists, a rescan would bring back anything you
removed from the database by hand.

**Tested against schema v1:** deleting a session row removes its messages,
summary and search hits. However:
- the project summary built from it, and the project's notes, stay searchable;
- deleted words remain in the database file. The search index keeps them even
  with `secure_delete` on, until the index is optimized.

**Proposed:** `memoryd forget --session <id>` or `--project <path>`
1. Show what will go and ask for confirmation.
2. In one transaction: delete the rows, drop the project summary (rebuilt
   later), drop entities with no mentions left, and write a tombstone that every
   scan checks.
3. Erase: `secure_delete` on, `optimize` both search tables, truncate the WAL.
   (Tested with SQLite 3.40: the deleted words are gone from the file.)

Tombstones go into backups, so a restore doesn't bring anything back. Old
commits in the backup repo would still hold it; removing it there means
rewriting git history.

## 4. Session IDs

**Today:** `sessions` is unique on `(tool, external_id)`. Notes, projects and
search rows use local integer ids.

**Proposed `external_id`**

| Tool | ID | Trap |
|---|---|---|
| Claude Code | `sessionId`; subagents `<sessionId>/<agentId>` | Subagent lines carry the parent's `sessionId`. A fork copies history into a new ID |
| Codex | `SessionMeta.id` | `session_id` is the root thread's ID, shared by its subagents. Reverted threads get new file names |
| OpenCode, Kilo | `session.id` | Two table generations: `session`/`message`/`part` and `session_v2`/`session_part` |
| Kilo legacy | task folder name | May also appear in `kilo.db` after migration (unverified) |
| Command Code | ID in the header line | Known from docs only |
| FreeBuff | `<project folder>/<chatId>` | `chatId` is a timestamp, and the folder is a basename, so two repos named `app` share it |

- Anything that leaves the database (MCP results, backups) uses
  `tool:external_id` or a note `uid`. Integer ids change on restore.
- `path:` project keys are stored relative to home (`path:~/code/app`), so they
  match after moving to another machine or user name.

## 5. Incremental indexing

**Today:** `sources` has columns for a stat signature, content hash and adapter
version. No code uses them, and there is no per-session fingerprint.

**Proposed scan**
1. Expand each tool's registry patterns and call `list`.
2. Fingerprint per session. Files: size and mtime of each. Databases: newest
   `time_updated` and row count over that session's rows. The database file's
   mtime is not enough (writes land in `-wal`).
3. Skip a session whose fingerprint and adapter version are unchanged.
4. Otherwise load, redact and hash it. Only if the hash changed, replace its
   messages in one transaction, which also marks its summary stale.
5. Ignore a last line with no newline: it is still being written.
6. A vanished file is marked missing and its sessions stay. A moved file (Codex
   archiving) re-attaches by `external_id`.

The watcher (stage 6) will wait for a quiet period before re-reading an active
session.

## Schema

Add `0002`; don't edit `0001`, which `init` may already have applied on your
machine. It needs `sessions.fingerprint`, `sessions.redaction_version`,
`notes.uid` and a `forgotten` tombstone table.

## Decisions for you

| # | Question | Recommendation |
|---|---|---|
| 1 | Move redaction into stage 2? | Yes |
| 2 | Build `forget` in stage 2? | Yes, since redaction will miss things |
| 3 | A session deleted inside its tool: keep it in memory? | Keep; `forget` removes it |
| 4 | Store the model's "thinking" text? | No: large and of little use |
| 5 | Build the MCP server before summaries (swap stages 3 and 4)? | Yes: search works without a model |

**Stage 2 would then be:** migration 0002, `scan` (also run by `init`), the
Claude Code adapter including subagents, redaction, grouping by git repository,
`forget`, and tests built from the structures your probe report shows.
