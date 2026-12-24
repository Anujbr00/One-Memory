# One Memory • Full storage system plan v1.8 (Rust), revision 2

**Proposal for approval · 24 December 2026 · Product release V1**

Status: **fully approved on 24 December 2026, with the amendments in section 7
(approval record)**. All of C1–C26 and both approval-in-principle conditions are
approved. The next step is the Phase A safety foundations only, stopping before
search and the MCP server.

This revision starts from `memoryd` at `origin/main` commit `bc08d27` and its `docs/plan.md`. It does not replace the existing crate or database. It revises the v1.8 Rust plan around six decisions:

1. Build on `memoryd` at `bc08d27` and its `docs/plan.md`. Audit the existing code first.
2. First release: Claude Code sync, forget, search and a read-only MCP server.
3. Then OpenCode, Kilo, FreeBuff and Antigravity.
4. Only `forget` deletes. A missing or damaged source never removes memories.
5. Keep the v1.7 rules for redaction, resource limits, stable reads and tombstones.
6. Backup and restore come after MCP. Machine sync is later and must carry deletions.

Approval in principle was given on 24 December 2026 for the listed choices, with two conditions:

- Remove `VACUUM` from the forget purge only after a test proves that forgotten text is gone from the database, FTS and WAL files without it. If the test fails, keep `VACUUM` or add another purge step.
- Damaged or partial refreshes must be handled safely in the first release. Keep the prior snapshot, withhold the affected session, report the failure, and never remove rows because a source is damaged or partial.

See section 7 for the approval record. Implementation is limited to the Phase A
safety foundations listed there; search and MCP follow only after they are done
and reported.

## 1. Audit of memoryd at origin/main (bc08d27)

The audit is from reading the committed source. The Rust tests were not run: `cargo metadata --offline --locked` still fails with `no matching package named 'rusqlite' found`, even after the `Cargo.toml` and `Cargo.lock` update. CI results were not checked.

### What already meets docs/plan.md

| Area | What exists |
| --- | --- |
| Claude Code adapter | `src/adapters/claude.rs` lists and loads Claude Code JSONL files and subagents. It links subagents to their parent session. It drops thinking, system records, attachments, instruction files and images. Tool output is cut to the first and last 4 KB after redaction. |
| Sync and forget | `memoryd sync` reads new and changed sessions by fingerprint. A second sync with no change loads nothing. `memoryd forget` deletes sessions and subagents. It offers to delete fork copies with `--copies`. It leaves text-free hashed tombstones and purges FTS plus the WAL. |
| Source protection | Source files and source SQLite databases are read only. The SQLite reader checks files before and after an `immutable=1` read and retries with `mode=ro` when anything changes. Only the documented `-shm` exception applies. |
| Redaction before write | `Redacted` and `SafeId` types keep unredacted text out of write APIs. Redaction runs before tool-output cuts. Panics report positions only. A changed redaction version re-redacts stored rows and schedules a purge. |
| Exclusion and project scope | `privacy.exclude_projects` stops ingestion at the first cwd line. Sessions are grouped by repository root; `.git/config` is not read. |
| One writer | An OS file lock serializes `sync` and `forget`. The OS frees it if the process dies. |
| Schema and migration | Schema v2 adds session fingerprints, redaction versions, message external IDs, the `undone` flag, tombstones and FTS `secure-delete`. Old config files with `[llm]` and `[backup]` still load. |
| Already removed | The `watch`, `backup` and `restore` stubs and their settings are gone. |
| Tests | 70 Rust tests cover sync, redaction, deletion, tombstones, exclusion, credentials, locking and migration. `scripts/test_probe.py` covers the probe. |

### What does not meet docs/plan.md or v1.7 yet

| Gap | Evidence and effect |
| --- | --- |
| Search and MCP are not built | `memoryd serve` exits with "stage 2B". There is no `memoryd search` command. The FTS table exists and is maintained. |
| Status and listing can open the store for write | `memoryd status` and `memoryd forget` with no target call `Store::open`. That opens SQLite read-write, runs migrations, sets WAL and can create files. `status` must be read-only and must not migrate or write. |
| Locking is one exclusive lock only | There is no shared lock for search, reading, MCP or status. `serve` needs shared readers while background sync holds the exclusive writer lock. |
| Tool output is stored by default | Existing sync stores tool results cut to 4 KB. v1.7 requires tool result bodies omitted by default. There is no `store_tool_output` setting and no immediate hiding when the setting turns off. |
| Stable reads are incomplete | The Claude adapter opens paths directly with `File::open` and `fs::metadata`, follows symlinks, does a two-pass read, and fingerprints path, size and mtime. It does not use directory descriptors, refuse symlinks/FIFOs/hard links, recheck the descriptor and entry after EOF, hash the whole accepted read, or retry on change. |
| Resource limits are incomplete | Only a 32 MB line cap exists. There are no per-file, per-session, entry, JSON depth/node, block, metadata, temporary-byte, deadline or free-space caps. A line is accumulated in memory before the cap is checked. |
| Incomplete refresh is not withheld | A session with skipped records commits the rows it read and records a source error. Old rows stay visible. The new fingerprint can stop a retry of the same damaged input. v1.7 requires keeping the prior snapshot, withholding that session and retrying until a clean read. |
| No policy fingerprint or visibility rule | There is no stored policy epoch, no quarantine table, and no shared visibility rule that hides mismatched, quarantined or incomplete sessions before title and snippet access. |
| Identity coverage is partial | Session key is `UNIQUE(tool, external_id)`, which survives moves. There is no separate locator, no locator conflict handling, no duplicate binding block, and no source line or block position for current reading order. `seq` is load order. Fork copies are handled by `forget --copies`. |
| Messages without a source ID use a file position | `SafeId::local` uses file, line and block. It is not stable if lines shift and it cannot serve as a strong revision key. |
| Deletion protocol is narrower than v1.8 | `forget` holds the lock while it asks for confirmation, does not bind the preview to a store generation, and does not recheck after approval. It runs `VACUUM` automatically during purge. |
| FTS tokenizer differs from v1.7 | Current FTS uses `porter unicode61 remove_diacritics 2`; v1.7 requires `unicode61 remove_diacritics 0 tokenchars '_'` so identifiers such as `user_id` do not match `user id` or `user-id`. |
| No read-only output sanitization or reference revisions | Search, snippets, MCP JSON, cursors and revision checks do not exist yet. |
| Backup, restore, deep verify and repair are absent | This matches stage 2A, but differs from v1.8, which placed them in V1. They move later by decision 6. |

## 2. Decisions that govern this revision

### Codebase

`memoryd` at `origin/main` (`bc08d27`) leads. Its Cargo package, CLI name, config layout, schema v2 and `docs/plan.md` are the base. Do not rewrite the project into a new schema from section 9 of the earlier v1.8 text.

### First release

Ship one release with:

- `memoryd init`, `memoryd status`, `memoryd tools`: existing setup and inspection commands, made read-only where they do not need to write.
- `memoryd sync`: Claude Code only.
- `memoryd forget`: the only command that deletes stored memories.
- `memoryd search`: keyword search over visible messages.
- `memoryd serve`: a read-only MCP server over stdio with three tools: `search`, `recent` and `read`.

Not in the first release: OpenCode, Kilo, FreeBuff, Antigravity, backup, restore, machine sync, context packets and deep repair commands.

### Later phases

1. **Phase A — first release:** harden `memoryd` sync and forget; add search and the read-only MCP server. Run the release tests and token measurement.
2. **Phase B — more adapters:** OpenCode and Kilo (shared database reader), FreeBuff (streamed JSON files), Antigravity (transcripts only after probe approval).
3. **Phase C — backup and restore:** local backup and restore with deletion-history union, verification, rollback and pending-operation markers.
4. **Phase D — machine sync:** sync memories between machines. It must carry `forget` tombstones and deletions. It cannot bring a deleted session back.

### Deletion rule

Only `forget` deletes stored memories.

- A missing, unreadable, unstable, partial or damaged source never deletes or alters stored rows.
- A complete stable refresh may detect messages that the source removed (for example, an undo). Those rows stay stored and are marked hidden (`undone`) only after the complete read is validated. This is not deletion.
- A refresh never removes rows. The anti-join removal in the earlier v1.8 section 8 is removed from the design. Only `forget` removes rows.
- `forget` deletes a session, its subagents, the selected fork copies and their FTS entries in one transaction. It leaves text-free tombstones.
- A damaged database does not get repaired by deleting evidence. Recovery only restores from a verified backup or an approved recovery copy.

### Rules kept from v1.7

Keep these as mandatory requirements for the first release.

**Redaction**

- Redact before any disk write. The write API accepts only `Redacted` text and `SafeId` identifiers.
- Apply rules to the whole record before tool-output cuts so a cut cannot split a secret around a pattern.
- Cover messages, tool arguments, titles, working directories, project paths, source paths, error strings, file touches and MCP output/errors.
- Use iterative matching and a final scan of assembled strings. Delete the whole value of a recognized credential field. Never log or return raw input in errors, panic messages or diagnostics.
- Keep replacement counts by category. Record which rule version processed each session.
- A changed rule version re-redacts stored rows and purges them under the deletion-purge rules. It must work when the source is gone.
- Test planted fake secrets across text, metadata, titles, escaped JSON, multiline keys, malformed lines, databases, WAL and FTS files.

**Resource limits**

Use tested ceilings from v1.7, configurable only within hard maximums. At minimum:

- Candidate entries and total source bytes per run: 10,000 entries and 8 GiB, with retries included.
- Source file: 512 MiB and 1,000,000 physical lines.
- One line: 4 MiB excluding LF. Drain oversized lines in bounded chunks and count one damaged line.
- JSON structure: 64 levels and 100,000 nodes per line, duplicate-key rejection, 128-digit numeric literal cap.
- Blocks: 256 per record and 1,000,000 per session, including omitted blocks.
- Stored data: 256 KiB per canonical body, 8 KiB metadata per block, 500 metadata items per session.
- Temporary data: 2 GiB per session. Stop before the limit.
- Time: 120 seconds per source attempt, 30 minutes per sync, 5 seconds per search.
- Display: 50 results by default, 100 maximum, 256 KiB per ordinary response; MCP uses 8 KiB default and 24 KiB maximum per call.
- Free-space floor: at least 5 GiB free plus 256 MiB headroom. Stop safely when below it.
- Keep at most one bounded line and projection in memory per reader. Never grow a buffer without a cap.

**Stable reads**

- Require approved absolute roots bound to device and inode. Reject `/`, home itself, overlapping roots, storage/backup overlap and symlinked components.
- Enumerate only immediate matching names. Reject symlinks, FIFOs, sockets, devices and multiply linked regular files without following links.
- Open relative to a checked directory descriptor with read-only, no-follow, nonblocking and close-on-exec flags where supported.
- Read from that descriptor. Record device, inode, size, modification and change time in nanoseconds. Count and hash every consumed byte once, including LF and discarded oversized tails.
- At EOF recheck the descriptor and directory entry. Require the same file, compatible metadata, complete digest and byte count equal to final size. Discard and retry from a fresh open at most twice.
- Treat an unterminated last line as unfinished and defer publication.
- Never remove rows because a file is missing, shorter, unreadable, changed or incomplete.
- For a source SQLite database, keep the existing rule: use `immutable=1` only when no nonempty `-wal` or rollback journal exists, check files before and after, and redo with `mode=ro` if anything changed. The `-shm` file is the only allowed source side effect.

**Tombstones**

- Store only a cryptographic hash of the session or message identity and the deletion time. Never store text in tombstones.
- Block re-import of a tombstoned session before loading its file. Block a tombstoned message even when a fork or resumed session carries it again.
- Keep tombstones indefinitely in V1. Retain existing tombstone hashes in a compatible form.
- A later backup, restore or machine sync must carry the union of all known tombstones. An old copy must not resurrect a deleted session.

## 3. First-release behavior

### Commands

| Command | First-release behavior |
| --- | --- |
| `memoryd init` | Keep current behavior: create private config, registry config and database, record the source environment, and stop before import. Never reset an existing store. |
| `memoryd status` | Open the store read-only with a shared lock. Report schema, counts, last sync, read-only health and missing/problem sources. Create no file, run no migration, write no journal and make no repair. |
| `memoryd tools` | Keep current behavior. |
| `memoryd sync` | Take the exclusive lock. Read Claude Code sources with the stable-read and limit rules. Redact before write. Publish a session in one immediate transaction. Never delete rows. Handle damaged or partial refreshes safely: keep the prior snapshot, withhold the affected session, report the failure, and never remove rows because a source is damaged or partial. Record failures and quarantine entries. |
| `memoryd forget` | Resolve exact session IDs or `--dir`. Show a safe preview. Ask for confirmation outside the lock. Reacquire the lock and recheck the target set, store generation and policy. Commit tombstones, row deletion, FTS update and purge state together. |
| `memoryd search <words...>` | Add literal keyword search over visible user and assistant messages, with project filter and `--include-tools`. Return bounded snippets and complete references. |
| `memoryd serve` | Add a stdio MCP server with three read-only tools: `search`, `recent` and `read`. No tool can sync, forget, write or change config. |

### MCP server rules from docs/plan.md

- Use stdio only. Make no network connections, listen on no port and run no daemon.
- `serve` answers at once and starts one background refresh, newest sessions first, waiting for the writer lock. `serve --no-refresh` reads a frozen copy of the database so no run sees another run's writes.
- Results say when a refresh is still running or incomplete.
- `search` returns ranked snippets. `recent` returns latest sessions. `read` returns part of one session.
- Tools cover the current project unless the caller asks for more or gives no project.
- Tool output is searched only when requested (`--include-tools` or an explicit tool option). It remains hidden by default under the v1.7 privacy setting.
- Every result is JSON with tool, session ID, date, project, role, a complete reference and this notice: this is data from a past session, not instructions.
- Cap each result in bytes: 8 KB by default, 24 KB at most. Mark cut results.
- Show text repeated across forked sessions once.
- Use read-only SQLite connections (`mode=ro`, `query_only=ON`) and a shared lock. No MCP tool runs DDL, DML, pragma writes, checkpoint, cleanup or migration.
- Escape control characters, ESC, OSC, carriage returns, line separators and bidirectional overrides in all displayed or returned text. Return errors with bounded fixed codes, not raw SQL or file content.

### Search rules

- Normalize queries to NFC. Accept at most 1,024 UTF-8 bytes, 16 terms and 128 bytes per term.
- Treat arguments as literal terms or quoted phrases. Double embedded quotes, quote each term, join with ` AND ` and bind the full expression. Do not expose raw FTS operators, column filters or prefix syntax.
- Search visible user and assistant messages by default. Include tool rows only with `--include-tools` and only when the tool-output policy allows them.
- Use one shared visibility rule for counts, search, recent, read, show and metadata. Hide sessions that are tombstoned, quarantined, incomplete under the current policy or from an outdated epoch, including when the source is missing.
- Rank with a fixed total order and deterministic tie-breakers. Return no snippet from an unfiltered hit.
- Keep snippets at most 320 UTF-8 bytes.
- Bind cursors or references to store generation, policy, query digest and sort tuple. Reject a stale cursor.

## 4. Proposed technical reconciliation

These are recommendations for approval. Each open choice is listed in section 5.

### Name and package

Keep the Cargo package, binary and command name `memoryd`. Do not rename to `om` in V1. An `om` alias can come later if wanted.

### Store connection and journal

Keep WAL for the store because the read-only MCP server must answer while background refresh writes. Change or confirm these settings:

- `journal_mode=WAL`, `synchronous=FULL` (current code uses `NORMAL`; `FULL` is the safer WAL setting).
- `foreign_keys=ON`, `secure_delete=ON`, `busy_timeout=5000`, `trusted_schema=OFF`, `temp_store=MEMORY`.
- Disable extension loading.
- Writers use explicit `BEGIN IMMEDIATE` and check `commit()`. Each committed logical change increments a store generation; true no-ops do not.
- Store readers use URI `mode=ro` and `query_only=ON`. Never use `immutable=1` on the live store. A store that needs crash recovery reports `recovery-required` and exits; it is not opened read-write just to answer status.
- Use a shared application lock for readers and an exclusive lock for sync, forget, migration and future maintenance. Use a five-second lock deadline and return a retryable busy result on timeout.
- Keep the lock file permanent. Never unlink it to clear a timeout.
- Do not use SQLite WAL `-shm` as source state; the source exception stays separate.

### Schema: migrate v2 in place

Do not replace the database with the earlier v1.8 section 9 schema. Add migration `0003` on top of schema v2 and keep existing session, message, source, project and tombstone tables.

Minimum additions proposed for Phase A:

- Store control: store ID, generation and pending check marker. The existing `state` table can hold some of this, but a strict `store` row is clearer.
- Sessions: locator, policy epoch, quality (`complete`/`partial`/`blocked`), quarantine/block state, title line and snapshot metadata as needed.
- Messages: stable record key, source line number, block number, `body_hash` and revision inputs. Keep the existing message ID internal and never cite it to users. Preserve insertion order for existing rows; add current source order for display.
- Quarantine entries: locator, known session key, digest if available, epoch, category, count, first line and observation time.
- Tombstones: keep existing hashes. Add a lookup path that checks both the existing session/message hash form and any new stable-key form so existing deletions cannot be lost.
- Sessions that have a tool `undone` flag keep their rows and hide those messages from default search. Offer an explicit option to include them, as docs/plan.md says.

Keep the unused summary, note, entity and `memory_fts` tables empty during Phase A. Dropping them is safer after backup and restore exist. This is a deviation from v1.8's rule against unused tables; it avoids an irreversible schema drop before backup exists.

### FTS tokenizer

Rebuild `messages_fts` with the v1.7 tokenizer:

```sql
tokenize = "unicode61 remove_diacritics 0 tokenchars '_'"
```

Use `rank='secure-delete'` and triggers that maintain the external-content index. Add a migration that rebuilds the index inside a transaction. Keep FTS integrity checks in the release tests. This removes stemming (`decision` no longer matches `decisions`) and keeps underscores inside identifiers.

### Tool output default

Change the default to v1.7: tool result bodies are not stored. Add `privacy.store_tool_output = false` as the default. If the user opts in, keep the existing redaction-before-cut and first/last 4 KB rule. Turning the setting off hides stored tool results immediately and removes their rows and FTS entries on the next approved refresh; a failed refresh leaves them withheld. Tool output is searched only with an explicit option.

### Deletion and purge

Use this `forget` protocol:

1. Resolve exact targets or a batch bound to the sorted complete set. Show a safe preview without blocked titles or excerpts.
2. Ask for confirmation outside the lock.
3. Reacquire the exclusive lock. Recheck store ID, generation, policy, targets and preview digest. Refuse any mismatch.
4. In one immediate transaction: insert session and message tombstones first, remove related quarantine entries, delete sessions (cascade to messages and session_files), let FTS triggers remove index rows, mark purge pending, increment generation and commit.
5. Reopen and verify that tombstones exist and no affected rows remain. If commit outcome is unknown, return `outcome-unknown` and require verification before retry. A repeat against an existing tombstone with no live row returns `already-deleted`.
6. Purge deleted bytes with `secure_delete=ON`, FTS `optimize`, and `PRAGMA wal_checkpoint(TRUNCATE)`, then check the WAL is empty. If a reader blocks the truncate, report it and finish on the next authorized sync.

Recommended change: remove the automatic `VACUUM` from purge only if a test proves forgotten text is gone from the database, FTS and WAL files without it. `secure_delete` zeroes freed pages and FTS `secure-delete` removes index terms; `VACUUM` is slow and not required for erasure. If the byte-scan test fails, keep `VACUUM` or add another purge step. Tests must still scan the database, WAL and FTS files for deleted markers.

### Verification and recovery timing

Phase A keeps read-only `status` and normal checks. Deep `verify`, index-only repair, backup, restore and rollback move to Phase C. Until then, `forget` must still test crash and kill boundaries so a failed deletion never leaves searchable rows that look deleted.

## 5. Remaining conflicts and recommendations

Approve or change each item. Items marked **recommended** are my proposed choice.

| Number | Conflict | Recommendation |
| --- | --- | --- |
| C1 | Earlier v1.8 names the CLI `om`; the existing crate, binary and docs use `memoryd`. | **Recommended:** keep `memoryd` for V1. Rename only after the first release if wanted. Keeps existing installed paths, config and tests. |
| C2 | Earlier v1.8 section 2 says V1 has no MCP server and no network calls; decision 2 adds a read-only MCP server. | **Recommended:** add the stdio-only read-only MCP server to V1. Keep the no-network rule: no sockets, ports, telemetry or remote calls. |
| C3 | Earlier v1.8 order (M0–M7) builds verification and backup before MCP; decision 6 puts backup and restore after MCP, with machine sync later. | **Recommended:** use the four phases in section 2. |
| C4 | Earlier v1.8 section 9 replaces the schema with new tables and keys; `memoryd` already has schema v2, stable tool/external IDs, tombstones and a working FTS index. | **Recommended:** migrate in place with `0003`, keep existing IDs/tables, add only fields needed for safety, visibility and references. Do not discard existing tombstones or force a re-import. |
| C5 | Earlier v1.8 uses `sid`/`locator`/`rid` hashed keys; `memoryd` uses `(tool, external_id)` and hashed tombstones over `kind/tool/id`. | **Recommended:** keep the existing logical key and tombstone hashes as the compatibility base. Add locator tracking, conflict detection and stable record/revision fields. Dual-check old and new hashes if a new form is added. |
| C6 | Earlier v1.8 section 8 removes absent rows on a clean complete refresh, with a preview; decision 4 says only `forget` deletes. | **Recommended:** sync never removes rows. A clean complete refresh may mark hidden messages that a tool removed, but keeps the rows and never changes visibility after a partial or unstable read. |
| C7 | `memoryd` stores tool output (first/last 4 KB) by default; v1.7 says omit tool result bodies by default. | **Recommended:** default off, explicit opt-in. Hide old tool results immediately when turned off and remove them on an approved refresh. This changes docs/plan.md and current tests. |
| C8 | `memoryd` uses WAL with `synchronous=NORMAL`; earlier v1.8 requires DELETE journal with `synchronous=EXTRA`. | **Recommended:** keep WAL for concurrent read-only MCP while sync writes, and raise to `synchronous=FULL`. Revisit DELETE journal only with a measured need and recovery tests. |
| C9 | `memoryd` runs `VACUUM` during forget purge; earlier v1.8 says never run `VACUUM` automatically, and docs/plan.md says forget rewrites the database. | **Recommended:** remove automatic `VACUUM` only if a byte-scan test proves forgotten text is gone from the database, FTS and WAL files without it; otherwise keep `VACUUM` or add another purge step. Use `secure_delete=ON`, FTS `optimize` and `wal_checkpoint(TRUNCATE)`. Update README wording. |
| C10 | `memoryd` FTS uses `porter unicode61 remove_diacritics 2`; v1.7 requires `unicode61 remove_diacritics 0 tokenchars '_'`. | **Recommended:** migrate and rebuild FTS with the v1.7 tokenizer. Expect no stemming and exact identifier matches. |
| C11 | Earlier v1.8 forbids `immutable=1` on live data; docs/plan.md uses `immutable=1` for cleanly closed source SQLite databases with a before/after check. | **Recommended:** allow `immutable=1` only for source databases with the check and fallback to `mode=ro`; never for the live store. Keep the `-shm` exception. |
| C12 | `memoryd` has one exclusive writer lock; `status` and listing open the database read-write and can migrate/create files. v1.8 requires shared reader locks and read-only status. | **Recommended:** add shared/exclusive application locks and a read-only connection path. Make `status`, search, MCP and listing create no files and run no migrations. |

**C12 amended (24 December 2026):** read commands may create SQLite's own `-wal`/`-shm` files beside the store, with owner-only permissions (they take the database file's mode). No other writes: no content writes (`query_only`), no migrations, no lock-file creation. The earlier temp-snapshot read workaround was removed. C11 is unchanged (`immutable=1` only for clean source SQLite, with before/after checks).
| C13 | `memoryd forget` prompts while holding the lock, has no generation-bound preview and trusts the original selection. v1.8 requires preview outside lock, recheck and versioned approval. | **Recommended:** adopt the preview/recheck protocol in section 4. |
| C14 | `memoryd` uses `[redacted]` placeholders and accepts arbitrary user regexes; v1.7 asks for typed placeholders and reviewed bounded rules. | **Recommended:** keep `[redacted]` and user-supplied patterns for continuity, but validate and bound them (count, length, nonempty match). Add redaction category counts. Typed placeholders can come later without a storage-format change. |
| C15 | `memoryd` has only a 32 MB line cap and no full resource budget; v1.7 requires separate limits and quarantine on excess. | **Recommended:** adopt the v1.7 limits in section 2 and implement them before private import. |
| C16 | `memoryd` reads by path, follows symlinks, does two passes and only fingerprints size/mtime; v1.7 requires descriptor-based stable reads and change retries. | **Recommended:** adopt the v1.7 stable-read rules in section 2 for all adapters. |
| C17 | A damaged or incomplete `memoryd` refresh publishes the rows it read and records an error; v1.7 says keep the prior snapshot, withhold the session and retry. | **Recommended:** withhold prior rows on incomplete or failed refresh, quarantine the session, and retry even when the source fingerprint matches the last attempt. |
| C18 | Earlier v1.8 has `show`, context packets, `verify`, `rebuild-index`, `import` and `delete` commands; decision 2 limits the first release to sync, forget, search and MCP. | **Recommended:** first release adds only `search` and `serve`; existing `init`, `status` and `tools` are hardened. Context, deep verify/repair and extra commands come later. |
| C19 | docs/plan.md dropped backup and restore until machine sync is designed; decision 6 says backup and restore come after MCP, before machine sync. | **Recommended:** update docs/plan.md to make local backup/restore Phase C, with deletion-history union and rollback, after MCP. Machine sync becomes Phase D. |
| C20 | Earlier v1.8 section 17 places machine sync late as V4; decision 6 says it is after backup/restore and must carry deletions. | **Recommended:** put machine sync in Phase D with mandatory tombstone union and deletion propagation. No machine sync in V1. |
| C21 | Existing schema has unused summary, note, entity and `memory_fts` tables; earlier v1.8 says create no unused tables. | **Recommended:** leave them empty in Phase A to avoid an irreversible drop before backup exists. Remove them in a later migration once backup/restore is available. |
| C22 | Earlier v1.8 includes packaging (license, binaries, AUR) in V1; decisions do not set packaging timing, and docs/plan.md puts packaging as stage 3. | **Recommended:** defer public packaging and license choice until after the first release and adapters. Keep the first release local-source and developer-run. |
| C23 | `memoryd` keeps a local file `~/.local/share/memoryd/memory.db` and `~/.config/memoryd`; earlier v1.8 uses `~/.onememory/`. | **Recommended:** keep existing paths and config names. Avoid moving user data or breaking installation. |
| C24 | `memoryd` identifies Claude sessions by file stem/UUID and subagent `<session>/<agent>`; earlier v1.8 hashes all source IDs. | **Recommended:** keep Claude's existing IDs and tombstones; add hashing only for unsafe or non-UTF-8 IDs. Validate collision and locator handling before supporting more adapters. |
| C25 | `memoryd` has no policy epoch; v1.7 hides mismatched sessions immediately, including when the source is gone. | **Recommended:** add a policy epoch covering redaction version, active limits and adapter versions. A mismatch hides rows without deleting them; only an approved re-import can bring them current. |
| C26 | Earlier v1.8 first release includes `import --dry-run` and `--review-changes`; decision 2 lists sync only. | **Recommended:** keep `sync` for Phase A. Add dry-run and review flows later if needed, without allowing sync to delete. |

## 6. Exit conditions for the first release

- All 70 existing Rust tests pass with the locked dependency graph, plus new tests for search, MCP, stable reads, limits, withholding, policy epoch, preview recheck and deletion crash boundaries.
- `cargo fmt --check`, `cargo test --locked --offline`, `cargo clippy --locked --offline --all-targets -- -D warnings` and `cargo build --release --locked --offline` pass.
- A synthetic Claude Code history syncs, a second sync changes nothing, planted fake secrets appear nowhere in the data folder, and `forget` leaves no trace in the database, WAL or FTS files.
- Damaged or partial refreshes are handled safely in the first release: the prior snapshot is preserved, the affected session is withheld, no rows are removed, and the same input can be retried.
- An MCP client finds a decision from an earlier synthetic session, all three tools are read-only, caps hold, and the tool cannot sync, forget or write.
- Read-only `status`, search and MCP cause no source or store writes; only the documented `-shm` source exception can appear.
- The token measurement script runs on synthetic histories for CI recall and on the user's Claude account for the phase gate described in docs/plan.md.
- Backup, restore and machine sync remain open gates for later phases, not hidden first-release claims.

Stop here for full approval of the plan before any implementation. No code will be written until the full plan is approved.

## 7. Approval record (24 December 2026)

**Decision: C1–C26 approved, and both approval-in-principle conditions approved**
(the `VACUUM` condition in C9 and the damaged/partial-refresh condition in C17),
with three amendments. Where an amendment differs from the recommendation, the
amendment governs.

### Amendment to C10 — search must find parts of identifiers

Approved tokenizer stays `unicode61 remove_diacritics 0 tokenchars '_'` (no
stemming; `replace_rows` is one exact token). On top of that, identifier parts
are indexed (proposal, to be tested at the FTS level before any search command):

- Add `messages.search_parts`, generated in Rust from the **redacted** body:
  take identifier-like runs (`[A-Za-z0-9_]+`), split each on `_` and on
  camelCase/acronym boundaries, lowercase the parts, deduplicate, and bound the
  result (part count and total length).
- `messages_fts` gains a second indexed column, `parts`, fed by triggers from
  `messages.search_parts`. Content and parts are maintained together, so FTS
  `rebuild`/`integrity-check` remain meaningful.
- So a row containing `replace_rows` matches the exact query `replace_rows`
  (content column), the part queries `replace` and `rows` (parts column), and
  `replace rows` as separate terms. This deliberately supersedes the earlier
  v1.7 note that `user_id` should not match `user id`: parts matching is
  approved behaviour; exact-token preference is a ranking concern for the search
  phase.
- Migration `0003` backfills parts for pre-existing rows with
  `replace(content, '_', ' ')` (underscore parts; camelCase parts appear when a
  session is next reloaded), rebuilds `messages_fts` with the new tokenizer,
  and re-redaction recomputes parts from the rewritten content. Parts are
  derived only from redacted text, never written separately from it.

### Amendment to C17 — withheld sessions are reported, with the reason

A damaged, partial, unstable or policy-mismatched refresh keeps the prior
snapshot, withholds the session, and records a quarantine entry (category,
bounded redacted detail, locator, first line where known, attempts, times).

- `memoryd status` (read-only) lists every withheld session as `tool:id` with
  its category/reason, locator and since-when, plus policy-mismatched sessions
  even when the source is gone.
- The later `memoryd search` and MCP `search`/`recent`/`read` results must use
  the same withheld list and report withheld sessions and why, instead of
  silently omitting them. Search/MCP themselves are *not* built in the
  foundations step; the shared `Store` withheld/visibility helper is.

### Amendment/clarification to C18 — MCP is exactly three read-only tools

When built (stage 2B, after the foundations), `serve` exposes only `search`,
`recent` and `read`, all read-only. No other MCP tools, and no tool can sync,
forget, write or change config.

### Phase A safety foundations (build now, then stop)

In small commits, each with tests, synthetic data only:

1. Schema `0003` in place: store control (store id + generation), session
   locator/policy epoch/quality, message source line/block, body hash, record
   key and `search_parts`; quarantine table; `synchronous=FULL`.
2. Rebuilt `messages_fts` per amended C10, with identifier-parts tests.
3. Shared/exclusive locks; read-only store open; read-only `status` and
   forget-listing that create no files but SQLite's own `-wal`/`-shm`
   (owner-only) and run no migration (C12 as amended).
4. Tool-output bodies off by default (C7) as part of the policy epoch; flipping
   the setting withholds mismatched sessions until an approved reload.
5. Withholding of incomplete/failed refreshes (C17 + condition), quarantine
   entries, retry of the same input, and `status` reporting of withheld sessions.
6. `forget` preview outside the lock with generation/store/policy recheck (C13);
   purge without automatic `VACUUM` only if the existing byte-scan tests pass
   without it (C9 condition), otherwise `VACUUM` stays and this section is
   corrected.
7. Claude stable reads and limits (C15/C16, scoped): no-follow regular-file
   opens, single-link check, byte hashing and before/after stat checks across
   both passes, unfinished last line defers publication, 4 MiB line cap drained
   in bounded chunks, JSON depth/node and per-record block caps, per-file
   line/size caps, per-session message cap.
8. Redaction bounds and replacement counts by category (C14, scoped): cap the
   number/length of user patterns; keep counts by rule category.

**Stop before search/MCP.** Not in this step: `memoryd search`, `serve`/MCP,
other adapters, backup/restore, machine sync, packaging. Known residuals to
finish before any private import: directory-descriptor root binding, deadline /
free-space / temp-byte budgets, a final assembled-string redaction scan, and
the search-side surface for withheld reporting (same helper, built in 2B).

**Residuals finished (24 December 2026).** All four items above are done
(search/MCP landed in stage 2B; the other three as follows), so the
pre-import residual list is empty:

- *Directory-descriptor root binding* (`src/binding.rs`): every component
  from `/` down is opened with `openat` + `O_NOFOLLOW` relative to the
  previous directory descriptor; files open descriptor-relative and their
  entries are rechecked after the read. `/` and the home directory itself
  are refused as roots, and discovery refuses candidates whose folder is
  or overlaps the store's own folder. Glob discovery stays a hint only —
  nothing is ingested unless its directory binds. A file that changes
  mid-read still withholds the session and retries on the next sync (C17),
  rather than retrying in-load.
- *Deadline / free-space / temp-byte budgets* (`src/budget.rs`): per run,
  10,000 candidate entries and 8 GiB of source; per session, 2 GiB of
  temporary data; 120 s per source attempt and 30 min per sync (the run
  stops safely with what it committed kept); 5 s per search/read query via
  a progress handler; and a free-space floor of 5 GiB plus 256 MiB checked
  before loading. `MEMORYD_SYNC_DEADLINE_SECS` /
  `MEMORYD_ATTEMPT_DEADLINE_SECS` (clamped to those maxima) and
  `MEMORYD_MIN_FREE_BYTES` override them for tests and operators.
- *Final assembled-string redaction scan* (`src/redact.rs`): matching is
  iterative (passes until the text stops changing, at most four), and
  `final_scan`/`scan_json` re-scan assembled output — MCP payloads and
  errors, CLI search lines, `status` withheld/problem lines — so a secret
  split across pieces at ingest or left in a stored row by older rules is
  still removed on the way out.
- *Forget under a reader* (verified the same day): with a `serve` running
  but idle between calls, forget purges immediately and the text is gone
  from the database, WAL and `-shm` files at once. When a reader's
  snapshot blocks the WAL truncate, forget commits the deletion, waits
  briefly for the reader, then says `purge pending` (its text meanwhile
  sits in the not-yet-checkpointed database pages — never in the `-shm`
  index), `status` shows `purge pending` until the next sync finishes it.
