# One Memory

**Pick up a coding session where you left off, even when you switch agents.**

One Memory indexes your coding conversations on your machine. Search for a
function, see which sessions touched its file, and give your next agent a
context packet with the decisions and unfinished work.

[Download Beta 1](https://github.com/Anujbr00/One-Memory/releases/tag/v0.1.0-beta.1) · [Try the demo](#try-the-demo) · [Web guide](docs/web.md) · [Privacy](#privacy)

![One Memory overview showing session activity, recent work, projects and the agent environment](docs/images/overview.png)

## From a question to the original conversation

Suppose you remember changing search ranking but can't remember the weights.
Search for `search_index`, open the project brief and follow **Source** next
to the decision. The highlighted reply sits alongside the conversation and
recorded tool calls. You can check the reasoning before carrying it into a
new session.

| Project brief | Conversation and recorded edits |
| --- | --- |
| [![Project files, current progress, decisions and next steps](docs/images/project.png)](docs/images/project.png) | [![Original conversation with a highlighted source and a requested edit](docs/images/session.png)](docs/images/session.png) |

- **Browse by project.** See recorded file paths, recent sessions and open tasks. Open a file's containing directory in your desktop file manager.
- **Search from your agent.** Connect an MCP client to `memoryd serve` for search, recent sessions, message retrieval and integration discovery.
- **Inspect your environment.** Browse detected agent tools, configured MCP servers, skills and plugins. Detection does not start servers.
- **Choose what leaves your machine.** Use local extracts or opt individual projects into Kilo review. Preview and approve each request, including batches of up to 100 short session excerpts.

**Beta scope** — Claude Code JSONL is the current import format. Other tools
can query memory over MCP. The file view reflects recorded activity and may
omit files. A recorded edit describes what the agent requested. Check your
working tree to confirm the result.

## Try the demo

With Rust 1.89+, Cargo, a C compiler and Python 3 installed, run these commands on Linux.

```sh
git clone https://github.com/Anujbr00/One-Memory.git
cd One-Memory
python3 scripts/demo.py
```

Open the private link printed in your terminal. The screenshots use example
sessions. The demo creates a temporary database and reads local integration
metadata. Ctrl+C closes the server and removes the temporary home.

## Install

Download the [Linux x86-64 beta (glibc 2.39+)](https://github.com/Anujbr00/One-Memory/releases/tag/v0.1.0-beta.1)
or build from the checkout above with `cargo install --locked --path .`.
The dashboard, SQLite and search engine ship in the `memoryd` binary.

```sh
memoryd init
# Review privacy settings in ~/.config/memoryd/config.toml before importing.
memoryd sync
memoryd web
```

Keep the launch link private. Run `memoryd sync` again to index new work,
then refresh the dashboard. Back up existing memory before upgrading to
schema v4. Earlier binaries may reject the upgraded database.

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
| `memoryd search <QUERY>` | Find messages by words or identifier parts |
| `memoryd web --port 0` | Start the dashboard and API on a free loopback port |
| `memoryd serve` | Serve search, recent, read and inventory over MCP stdio |

`forget` asks before deleting. If forks or resumed sessions repeat the same
messages, it offers to delete those too. `--yes` skips both questions and keeps
the copies; add `--copies` to delete them.

## What is stored

- **Stored:** your prompts, the agent's replies and compaction summaries, tool
  calls, which files the file
  tools read or changed, session titles and project folders.
- **Optional:** tool result bodies are off by default. Enable `privacy.store_tool_output` to retain redacted excerpts capped at the first and last 4 KB.
- **Not stored:** thinking, system prompts, tool definitions, attached and
  @-mentioned files, injected reminders, images and other binary data.
- **Instruction files** such as `CLAUDE.md`: not stored when Claude Code loads
  them or its file tools read or edit them. If a shell command or another tool
  prints one, its output follows the tool result setting.

It all goes into `~/.local/share/memoryd/memory.db`, readable only by you. The
database isn't encrypted. Sync and local extracts run offline. If you enable
Kilo review for a project and approve an individual preview, the web server
sends that request to Kilo. [Review privacy and limits](docs/web.md#project-intelligence)
before using this with private work.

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

## Data model

SQLite in WAL mode: [migrations/](migrations).

| Tables | Hold |
|---|---|
| `sessions`, `messages`, `session_files` | Session content, in one schema for every tool |
| `sources`, `session_sources` | Which files each session came from, and any that failed |
| `projects`, `project_paths` | One project per repository root |
| `tombstones` | Hashes of what `forget` removed |
| `messages_fts` | Full-text index over messages |

Project intelligence uses `project_intelligence` and `session_summaries`.

## Roadmap

- ~~1: skeleton, config, registry, schema~~
- ~~2A: Claude Code, redaction, `sync`, `forget`~~
- ~~2B: `search` and the MCP server~~
- 2C: OpenCode, Kilo Code, FreeBuff, Antigravity
- 3: wider platform packaging and project licensing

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


## Bundled web dependencies

The dashboard bundles [DOMPurify 3.5.2](https://github.com/cure53/DOMPurify/tree/3.5.2)
under its [Apache 2.0 license](src/web/ui/LICENSE-DOMPurify) and
[Lucide icons](src/web/ui/LICENSE-lucide). Assets load locally.
