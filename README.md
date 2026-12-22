# memoryd

Shared, local memory for AI coding agents. memoryd reads the session history
your tools already write, turns it into one searchable memory, and serves it to
any agent over MCP, so switching tools doesn't mean starting from zero.

**Status: stage 1 of 8.** The skeleton, config and registry formats and the
database schema are in place. It does not ingest anything yet.

## Install

Needs a recent stable Rust (`sudo pacman -S rust` on CachyOS).

```sh
git clone https://github.com/Anujbr00/One-Memory.git
cargo install --path One-Memory
memoryd init     # creates config, registry overrides and the database
memoryd tools    # every path memoryd will look at on this machine
```

## Why Rust

The watcher runs all day and every open agent starts its own MCP server, so
memory use and startup time matter. memoryd is one self-contained binary (SQLite
with full-text search built in, no Python or Node runtime). The stage 1 release
build is 3.2 MB; `init` and `status` peak at about 5 MB of RAM and finish in
under 10 ms (measured on a GitHub Actions runner).

## Commands

| Command            | What it does                               | Stage |
|--------------------|--------------------------------------------|-------|
| `memoryd init`     | Create config files and the database       | 1     |
| `memoryd status`   | Paths, counts, last scan and backup        | 1     |
| `memoryd tools`    | The registry, expanded for this machine    | 1     |
| `memoryd scan`     | Ingest new and changed sessions            | 2     |
| `memoryd serve`    | MCP server over stdio                      | 4     |
| `memoryd watch`    | Background watcher                         | 6     |
| `memoryd backup`   | Export to Markdown/JSON and push to git    | 8     |
| `memoryd restore`  | Rebuild the database from that repository  | 8     |

## Configuration

`memoryd init` writes `~/.config/memoryd/config.toml`; every key is optional.
See [config/config.template.toml](config/config.template.toml). Unknown keys are
errors, so typos don't silently do nothing. API keys are never stored there:
the config names an environment variable that holds the key.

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

| Tool                 | Where sessions live (defaults)                                      |
|----------------------|---------------------------------------------------------------------|
| Claude Code          | `~/.claude/projects/<project>/*.jsonl`, plus subagent files         |
| Codex CLI            | `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl[.zst]`                |
| OpenCode             | `~/.local/share/opencode/opencode*.db`                              |
| Kilo Code            | `~/.local/share/kilo/kilo*.db`                                      |
| Kilo Code (legacy)   | VS Code `globalStorage/kilocode.kilo-code/tasks/`, `~/.kilocode/`   |
| Command Code         | `~/.commandcode/projects/<project>/*.jsonl`                         |
| FreeBuff / Codebuff  | `~/.config/manicode/projects/<project>/chats/*/chat-messages.json`  |
| Gemini CLI           | `~/.gemini/tmp/<project>/chats/`, subagents one folder deeper       |
| Google Antigravity   | `~/.gemini/antigravity*/brain/` and `conversations/*.db`            |
| Hermes Agent         | `~/.hermes/state.db`, `~/.hermes/profiles/*/state.db`               |
| Zed                  | `~/.local/share/zed/threads/threads.db`                             |
| Zed (text threads)   | `~/.local/share/zed/conversations/*.zed.json`, older releases       |

These come from each tool's documentation or source code, except Antigravity,
which publishes no schema and follows third-party readers. Environment
overrides such as `CODEX_HOME` are honoured. FreeBuff and Codebuff share one
folder and their chats can't be told apart.

## Data model

SQLite in WAL mode, [migrations/0001_init.sql](migrations/0001_init.sql):

| Tables | Hold |
|---|---|
| `sources` | One row per file or database on disk, with a fingerprint so unchanged ones are skipped |
| `sessions`, `messages`, `session_files` | Raw content, parsed into one schema for every tool |
| `session_summaries`, `project_summaries` | Model-written text, cached by input hash |
| `projects`, `project_paths` | One project per git remote (or path), across all its clones |
| `notes` | What agents write with `add_note` |
| `entities`, `entity_mentions`, `entity_relations`, `project_links` | Cross-project links (stage 7) |
| `messages_fts`, `memory_fts` | Full-text search over raw messages and over summaries and notes |

Design points:

- **Sessions outlive their files.** Claude Code deletes transcripts after 30
  days by default; memoryd keeps what it has ingested.
- **Sessions are identified by the tool's own id**, not the file path, so a
  moved or compressed file isn't ingested twice.
- **Raw and generated text are separate**, so summaries can be rebuilt at any
  time.
- **Private by default.** Database and config files are owner-only. Nothing
  leaves the machine until you configure a model endpoint or a backup repo.

## Roadmap

1. ~~Skeleton, config and registry formats, SQLite schema~~
2. Discovery and the Claude Code adapter, end to end
3. Summaries with any OpenAI-compatible model, with secrets redacted
4. MCP server
5. Adapters for the other tools
6. Watcher daemon
7. Cross-project links and entities
8. GitHub backup and restore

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
