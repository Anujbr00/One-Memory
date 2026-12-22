# Plan (revision 2)

Approved. Stage 1 (skeleton, config, schema and the session probe) and 2A are
built; nothing after 2A is. This replaces the README roadmap and the proposals in
[architecture.md](architecture.md). Updated 2026-12-22 with your review.

**Recommendation:** build it, but keep it narrow. Read the history your agents
already write, keep it private in ways tests can check, and serve it through
three read-only MCP tools. agentmemory is far ahead as a general memory system,
so we shouldn't chase its features.

## Order

### 2A: core and Claude Code

- Adapters get two calls: `list` (session IDs and fingerprints) and `load`
  (one session, handed to the database message by message).
- Claude Code adapter. Subagents are `<session>/<agent>`, linked to their parent.
  Not stored: thinking, system prompts, tool definitions, instruction files,
  images. Tool output is cut to its first and last 4 KB.
- Redaction on every write, applied to a whole record before that cut, so the cut
  can't split a secret and hide it from the pattern. When rules improve, old rows
  are redacted again and purged like a delete.
- `memoryd sync` refreshes the index by hand (it replaces the `scan` stub).
  `memoryd forget` deletes. Excluded projects are never stored.
- One indexer at a time, through an OS file lock that is freed if its process
  dies. `sync` waits for it; `forget` takes it too.
- `init` records the source folders, so a refresh started by an agent sees the
  same ones.
- Sessions are grouped by repository root. `.git/config` isn't read, because
  remote URLs in it can hold tokens.
- Migration 0002: session fingerprint, redaction version, each message's ID in
  its tool, tombstones.
- Remove the `watch`, `backup` and `restore` stubs and the `[llm]` and `[backup]`
  settings. Config files that `init` already wrote must still load.

**Done when:** your history is in, a second `sync` loads nothing, planted fake
secrets appear nowhere in the data folder, and `forget` leaves no trace.

### 2B: search and the MCP server

- `memoryd search` and `memoryd serve` (stdio).
- `serve` answers at once and refreshes the index in the background, newest
  sessions first, waiting for the lock if another process holds it. Results say
  when a refresh hasn't finished.
- Three tools, all read-only: `search` (ranked snippets), `recent` (latest
  sessions) and `read` (part of one session). None can sync, forget or write.
  They cover the current project unless asked for more.
- Tool output is searched only on request. It is bulky, and the likeliest place
  for planted instructions.
- Every result is JSON with tool, session ID, date, project and role, and a
  notice that it is data from a past session, not instructions.
- Caps in bytes: 8 KB per call by default, 24 KB at most. Cut results say so.
- Text repeated across forked sessions is shown once.
- `serve --no-refresh` and the token measurement script.

memoryd makes no network connections. What an agent retrieves does go to that
agent's model provider, including text from other tools' sessions. Excluding a
project keeps it out.

**Done when:** an agent finds a decision made in an earlier session. Then measure
(below) before starting 2C.

### 2C: OpenCode, Kilo Code, FreeBuff, Antigravity

- One reader for OpenCode and Kilo databases that queries only session tables.
- FreeBuff: one JSON file per chat, parsed as a stream. Its IDs are a folder name
  plus a time, so two repos called `app` can collide. Your probe output may show
  a better key.
- Antigravity, after your probe output: transcripts only. Its protobuf databases
  stay undecoded.

### 3: packaging for other users

- Choose a license (the repo has none).
- Release binaries for Linux and macOS, and an AUR package.
- `init` shows what it found and asks before the first ingest.
- It prints the MCP setup command for each agent instead of editing their config.
- Docs: what is stored, where, how to delete it, what redaction misses, the
  `-shm` exception, and that cleanup in a tool keeps memoryd's copy.

### Later

- More agents: Codex CLI, Gemini CLI, Zed, Command Code, legacy Kilo Code.
- OpenClaw and Hermes. Before Hermes, decide whether its messaging-app chats are
  stored.
- Sync between machines. It has to carry `forget` with it.

### Dropped for now

`add_note`, summaries, the watcher, cross-project links, and GitHub backup and
restore (until sync is designed). Their tables in schema v1 stay empty. With no
backup, memoryd's database is the only copy of sessions that a tool has cleaned
up.

## Only `forget` deletes

- When a tool deletes or cleans up a session, as Claude Code does after 30 days,
  **memoryd keeps its copy**. The README and `init` say so.
- If a tool removes messages from a session it still has (an undo, say), memoryd
  keeps them too, but leaves them out of search unless asked.
- `forget` removes a session and its subagents. It lists other sessions that
  share its messages (forks copy history) and offers to delete those too. A
  tombstone stops any refresh from bringing it back.

## Never modifies source data

Source files and databases are opened read-only, and nothing is written in a
tool's folders, with one exception: **reading an SQLite database that is in use,
or wasn't closed cleanly, can create or update the `-shm` file beside it.** That
is SQLite's scratch index and holds no data.

A plain read-only open of a cleanly closed database would also create an empty
`-wal` (tested with SQLite 3.55, the version memoryd bundles). So when there is
no `-wal` or rollback journal with anything in it, memoryd opens the database
with `immutable=1`, which writes nothing. That mode ignores writers, so the
files (size, inode, and modification and change times) are checked before and
after; if anything changed, the read is thrown away and redone with `mode=ro`.

## Rules

| Rule | How | Test |
|---|---|---|
| Never modifies source data | As above | Source files are byte-identical after a `sync`; nothing new beside them except a live database's `-shm` |
| Never read credentials | Only registered session paths and named tables are opened | Unreadable credential files with marker text: no errors, marker nowhere |
| Redact before any disk write | The database accepts only a `Redacted` type; temp data stays in memory; errors and panics log positions, never content; sources are never copied | Search every byte of the data folder for planted fake secrets |
| Composite IDs with parent links | `tool:session[/agent]` and `parent_external_id` | A subagent links to its parent |
| Load only changed sessions | Fingerprint per session, plus adapter version | A second `sync` loads nothing |
| Stream large files | Record by record, a size limit per record (skips are counted), batched inserts | A large generated file stays under a memory limit |
| Only `forget` deletes | A re-read adds and updates messages, never removes them | Shorten and delete source fixtures: stored messages stay |
| `forget` purges index and WAL; text-free tombstones | Optimize both search indexes, `secure_delete`, truncate the WAL and check it worked. A tombstone is a hash of the ID | Byte search after `forget`; a `sync` restores nothing |
| One indexer at a time | OS file lock | Two processes started together take turns |
| MCP tools are read-only | Queries use read-only connections; no tool writes | No tool call changes the database |
| Retrieved memory is untrusted, with its source | Source fields and a notice; stored text stays inside a JSON string | A planted instruction can't escape its string |
| Cap per query | Byte limits | An oversized fixture stays under them |
| Synthetic fixtures only | All generated. Fake secrets are assembled at test time, so no token-shaped string is committed | Review |

## The five earlier decisions

From "Decisions for you" in [architecture.md](architecture.md):

| # | Decision | Now |
|---|---|---|
| 1 | Move redaction into stage 2 | In 2A. Your rule is wider: any disk write, not only the database |
| 2 | Build `forget` in stage 2 | In 2A. Tombstones hold hashes, because IDs and project paths can contain folder names |
| 3 | Keep a session its tool deleted | Confirmed: only `forget` deletes |
| 4 | Don't store thinking text | Kept, and extended to system prompts, tool definitions and instruction files |
| 5 | MCP server before summaries | Summaries are dropped for now |

That document's five design changes (adapters, redaction, deletion, session IDs,
incremental indexing) carry into 2A with two corrections: `load` streams instead
of returning a whole session in memory, and re-reading a session never removes
messages.

## Conflicts, settled

| Conflict | Outcome |
|---|---|
| Read-only server vs `add_note` | `add_note` dropped |
| No watcher, so who refreshes the index | Server start plus `memoryd sync`, one at a time |
| "Read-only sources" vs SQLite | "Never modifies source data", with the `-shm` exception |
| Delete vs GitHub backup | Backup removed until sync is designed |
| Delete vs a tool's cleanup | Only `forget` deletes |
| Delete vs forked copies | `forget` offers to delete them |
| Grouping by git remote vs credentials | Group by repository root |
| Stages your order left out | Dropped for now |

## Measuring token savings

The baseline is an agent working without memory, not one that loads its whole
history (agentmemory's 86% and 92% figures are against loading everything).

**Real tasks (this decides).** 10 tasks that depend on earlier work, such as "why
did we choose X?" or "finish the half-done change to Y". Each runs 3 times with
memory and 3 times without, 60 runs in all, on the same model, with
`claude -p --output-format json`.

- Same commit (reset before each run), `--model` pinned, `--strict-mcp-config`,
  `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`.
- With memory, `serve --no-refresh` reads a frozen copy of the database, so no
  run can see an earlier one.
- Each run passes or fails a check written beforehand.
- Tokens come from `modelUsage`, which includes subagents (`usage` doesn't):
  input, cache write, cache read and output, plus estimated cost.
- For each task, take the median of its 3 runs on each side. The result is the
  median saving across the 10 tasks.

**Idle cost:** extra tokens on a task that needs no memory (a few extra runs).

**In CI:** recall questions over synthetic histories: hit rate in the top 5 and
bytes returned per answer. This catches regressions; it says nothing about real
savings.

**Bar for starting 2C:** at least 20% fewer total tokens (all four kinds), at
least as many passes with memory as without, and under 500 tokens of idle cost.

You would run these, since they use your Claude account. I would write the
script.

## Compared with agentmemory

From the source and docs of
[agentmemory](https://github.com/rohitg00/agentmemory) 0.9.39 (commit 79e7558).
I did not run it.

| | agentmemory | memoryd (planned) |
|---|---|---|
| How history gets in | Live capture by agent hooks. Backfill: Claude Code transcripts (200 files by default, 1,000 at most); other tools one file at a time, your messages only | Reads each tool's session files, answers included; no hooks |
| Runs as | Node 20+ daemon on a pinned "iii engine", local ports 3111 and 3113 | One binary over stdio, no ports |
| MCP tools | 48 by default, 9 in core mode | 3, read-only |
| Redaction | Patterns and `<private>` tags before write | Patterns, plus a type that stops unredacted writes compiling |
| Forgetting a session | Removes its observations and summary. I found nothing that removes the first prompt and sentences an import derived from it | Removes everything derived and purges the bytes |
| Retrieved text | No "untrusted" label found | Source and notice on every result |
| Old memories | Decay and are evicted | Kept until you `forget` them |
| Search | BM25, optional vectors | BM25 only |
| Maturity | About 31k stars, very active, many agents | Skeleton only |

Neither catches every secret.

**Why build it anyway:** for one combination: your existing history with the
agents' answers, no unredacted copies, delete that removes the bytes, and a small
read-only server.

**When not to:** if you want full agent memory today, use agentmemory. If you
only want to search past sessions, try
[cass](https://github.com/Dicklesworthstone/coding_agent_session_search) first.
It already indexes Claude Code, Codex, OpenCode, Hermes, Antigravity and Codebuff
into local SQLite. Its README mentions no MCP server, it keeps unredacted copies
of source files unless `CASS_RAW_MIRROR=0`, it doesn't mention Kilo, and its
license has an OpenAI/Anthropic rider.

## My choices in this revision

New in revision 2, proposed by me rather than you:

1. Messages that a tool's undo removes are kept, but hidden from search unless
   asked.
2. The `immutable` read, which keeps the source exception to `-shm` alone.
3. The manual command is `memoryd sync`. The later feature is "sync between
   machines", so the two don't blur.
