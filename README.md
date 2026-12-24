# memoryd

Shared, local memory for AI coding agents. memoryd reads the session history
your tools already write and keeps a private, redacted copy in one database, so
that any agent can look things up in it later.

**Status: stage 2A of [the plan](docs/plan.md).** `memoryd sync` reads Claude
Code sessions, and `memoryd forget` deletes them. Search and the MCP server come
next (2B), so agents can't query it yet.

## Install

Needs Rust 1.89 or newer (`sudo pacman -S rust` on CachyOS).

```sh
git clone https://github.com/Anujbr00/One-Memory.git
cargo install --locked --path One-Memory
memoryd init     # creates the config and database
memoryd sync     # reads your sessions
```

## Commands

| Command | What it does |
|---|---|
| `memoryd init` | Creates the config files and database, and records where your tools keep sessions |
| `memoryd sync` | Reads new and changed sessions. It never deletes anything |
| `memoryd status` | Paths, counts, last sync, and files that couldn't be read |
| `memoryd tools` | Every path memoryd looks at on this machine |
| `memoryd forget` | Lists recent sessions |
| `memoryd forget <ID>...` | Deletes sessions for good. The start of an ID is enough |
| `memoryd forget --dir <DIR>` | Deletes every session run in `DIR` or below it |
| `memoryd serve` | MCP server. Not built yet (2B) |

`forget` asks before deleting. If forks or resumed sessions repeat the same
messages, it offers to delete those too. `--yes` skips both questions and keeps
the copies; add `--copies` to delete them.

## What is stored

- **Stored:** your prompts, the agent's replies and compaction summaries, tool
  calls and their output (cut to the first and last 4 KB), which files the file
  tools read or changed, session titles and project folders.
- **Not stored:** thinking, system prompts, tool definitions, attached and
  @-mentioned files, injected reminders, images and other binary data.
- **Instruction files** such as `CLAUDE.md`: not stored when Claude Code loads
  them or its file tools read or edit them. If a shell command or another tool
  prints one, that output is stored like any other.

It all goes into `~/.local/share/memoryd/memory.db`, readable only by you. The
database isn't encrypted, and memoryd makes no network connections.

## Privacy

- **Redaction happens before anything is written.** Common API keys, tokens,
  private keys and passwords are replaced with `[redacted]`. Add your own
  patterns with `privacy.redact_patterns`; the next `sync` also applies them to
  what is already stored.
- **Patterns miss things.** A secret in an unusual format will be stored as it
  is. `memoryd forget` is the backstop.
- **Excluded projects are never stored:** `privacy.exclude_projects`. Excluding
  a project later doesn't remove what is already stored; `sync` tells you, and
  `memoryd forget --dir` removes it.
- **Your tools' files are only read.** memoryd never changes them.

## Keeping and deleting

memoryd keeps its copy of a session after the tool deletes it, as Claude Code
does after 30 days. Messages that you rewind past are kept too, and marked.

Only `memoryd forget` deletes. It removes the sessions and their subagents from
the database and its search index, then rewrites the database and empties its
write-ahead log, so the text is gone from those files. (If another process is
reading the database, `forget` says so and the next `sync` finishes the job.)
A hash of each ID remains,
to stop a later `sync` bringing it back. The tool's own files are not touched,
and copies made by your backups or filesystem snapshots are out of reach.

## Limits

A sync stops itself (keeping what it already loaded) rather than run away:
at most 10,000 candidate files and 8 GiB of source per run, 2 GiB per
session, 120 seconds per source file, 30 minutes per sync, and it will not
load anything new when the disk has under about 5 GiB free. Searches give
up after 5 seconds. The deadlines and the free-space floor can be shortened
with the `MEMORYD_SYNC_DEADLINE_SECS`, `MEMORYD_ATTEMPT_DEADLINE_SECS` and
`MEMORYD_MIN_FREE_BYTES` environment variables.

## Configuration

`memoryd init` writes `~/.config/memoryd/config.toml`; every key is optional.
See [config/config.template.toml](config/config.template.toml). Unknown keys are
errors, so typos don't silently do nothing.

## Tool registry

[config/registry.toml](config/registry.toml) is compiled into the binary. Change
or add tools in `~/.config/memoryd/registry.toml`: reuse an `id` to override
just the keys you set, or add a new `id`.

```toml
[[tool]]
id = "my-agent"
name = "My Agent"
format = "claude-jsonl"                  # which adapter parses it
sessions = ["~/.my-agent/logs/*.jsonl"]  # one match = one source unit
```

| Tool | Where sessions live (defaults) | Read today |
|---|---|---|
| Claude Code | `~/.claude/projects/<project>/*.jsonl`, plus subagent files | Yes |
| Codex CLI | `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl[.zst]` | |
| OpenCode | `~/.local/share/opencode/opencode*.db` | |
| Kilo Code | `~/.local/share/kilo/kilo*.db` | |
| Kilo Code (legacy) | VS Code `globalStorage/kilocode.kilo-code/tasks/`, `~/.kilocode/` | |
| Command Code | `~/.commandcode/projects/<project>/*.jsonl` | |
| FreeBuff / Codebuff | `~/.config/manicode/projects/<project>/chats/*/chat-messages.json` | |
| Gemini CLI | `~/.gemini/tmp/<project>/chats/`, subagents one folder deeper | |
| Google Antigravity | `~/.gemini/antigravity*/brain/` and `conversations/*.db` | |
| Hermes Agent | `~/.hermes/state.db`, `~/.hermes/profiles/*/state.db` | |
| Zed | `~/.local/share/zed/threads/threads.db` | |
| Zed (text threads) | `~/.local/share/zed/conversations/*.zed.json`, older releases | |

These come from each tool's documentation or source code, except Antigravity,
which publishes no schema and follows third-party readers. Environment
overrides such as `CODEX_HOME` are honoured. FreeBuff and Codebuff share one
folder and their chats can't be told apart. `sync` names the tools that have
sessions here but no adapter yet.

## Speed

memoryd is one self-contained Rust binary, 5.1 MB, with SQLite built in. On a
GitHub Actions runner, a first `sync` of a 220 MB transcript took 1.2 s and
peaked at 16 MB of RAM. Running it again with nothing new took under 10 ms.

## Data model

SQLite in WAL mode: [migrations/](migrations).

| Tables | Hold |
|---|---|
| `sessions`, `messages`, `session_files` | Session content, in one schema for every tool |
| `sources`, `session_sources` | Which files each session came from, and any that failed |
| `projects`, `project_paths` | One project per repository root |
| `tombstones` | Hashes of what `forget` removed |
| `messages_fts` | Full-text index over messages, for 2B |

The summary, note and entity tables from stage 1 are unused.

## Roadmap

- ~~1: skeleton, config, registry, schema~~
- ~~2A: Claude Code, redaction, `sync`, `forget`~~
- 2B: `search` and the MCP server
- 2C: OpenCode, Kilo Code, FreeBuff, Antigravity
- 3: packaging for other users (and a license; the repo has none)

Details in [docs/plan.md](docs/plan.md).

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
python3 scripts/probe.py > probe.txt   # structure-only report of your session stores
python3 scripts/test_probe.py          # checks the probe leaks no names or text
```

The probe prints only names on its own allowlist; anything else appears as a
placeholder. It opens only session files and their companions, and only reads
them. `--legend probe-private.txt` shows you what the placeholders stand
for. Don't share that file, and read `probe.txt` before you share it. It needs
Python 3.11+; Zed's compressed threads also need Python 3.14+ or the `zstd`
command.

CI runs formatting, lints and tests on every push.
