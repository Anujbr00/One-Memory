<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/wordmark-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="docs/images/wordmark-light.svg">
    <img src="docs/images/wordmark-dark.svg" alt="One Memory" width="400">
  </picture>
</p>

<p align="center">
  <strong>Your next session starts with context.</strong><br>
  Local memory for AI coding agents. Search past work, revisit decisions, and keep moving.
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#inside-one-memory">Features</a> ·
  <a href="#connect-your-agent">MCP setup</a> ·
  <a href="docs/web.md">Web guide</a> ·
  <a href="docs/reference.md">Reference</a>
</p>

<p align="center">
  <a href="https://github.com/Anujbr00/One-Memory/releases/tag/v0.1.0-beta.1"><img alt="Beta 1" src="https://img.shields.io/badge/release-beta_1-9474E8?style=flat-square"></a>
  <img alt="Rust" src="https://img.shields.io/badge/built_with-Rust-CE422B?style=flat-square">
  <img alt="Linux x86_64" src="https://img.shields.io/badge/Linux-x86__64-6D7077?style=flat-square">
  <img alt="Local SQLite storage" src="https://img.shields.io/badge/storage-local_SQLite-527F92?style=flat-square">
</p>

<p align="center">
  <img src="docs/images/overview.png" alt="One Memory dashboard with activity trends, recent coding sessions, projects and agent integrations" width="100%">
</p>

## Keep the context

You fixed the bug last week. Now a different agent needs to know why.

One Memory reads your coding session history and puts it in a searchable local
database. Find the original conversation, follow the files the agent touched,
and bring the relevant context into your next session.

The web dashboard, search engine and SQLite storage ship together in one Rust binary.

## Install

### One line

With [GitHub CLI](https://cli.github.com/) installed and signed in through
`gh auth login`, run this in your terminal.

```sh
gh api -H 'Accept: application/vnd.github.raw+json' repos/Anujbr00/One-Memory/contents/install.sh | sh
```

The repository is currently private. Your GitHub account needs access to download
the installer and beta. The prebuilt binary requires **Linux x86_64, glibc 2.39+
and libgcc**.

The installer downloads Beta 1, verifies its SHA-256 checksum, checks that it
runs, and installs `~/.local/bin/memoryd`. It prints a PATH reminder if needed.
It does not import sessions or change your agent configuration.

### Open your memory

```sh
memoryd init
# Review ~/.config/memoryd/config.toml before importing your sessions.
memoryd sync
memoryd web
```

Open the private link printed in the terminal. Run `memoryd sync` again to
import new work, then refresh the dashboard.

<details>
<summary>Build from source or try the isolated demo</summary>

You need Rust 1.89+, Cargo and a C compiler. The demo also needs Python 3.

```sh
gh repo clone Anujbr00/One-Memory
cd One-Memory
cargo install --locked --path .
```

To explore example sessions without importing your history, run
`python3 scripts/demo.py` from the checkout. It creates a temporary database
and discovers local integration metadata. Ctrl+C removes the temporary home.

To choose a different installation directory for the binary, run
`sh install.sh --prefix /absolute/path`.

</details>

## Inside One Memory

| View | What you can do |
| :--- | :--- |
| **Overview** | Follow session activity, recent work and your projects in one place. |
| **Projects** | Read a brief of progress, decisions and next steps, with links to the original messages. |
| **Sessions** | Read conversations, inspect tool activity and review recorded edits. |
| **Files** | Find sessions that touched a path and open its containing folder on your desktop. |
| **Context** | Assemble a context packet for the next agent. |
| **Integrations** | Discover local agent tools, MCP servers, skills and plugins. |
| **Intelligence** | Keep extracts local or review an optional cloud summary request. |

### Decisions with a source

A project brief helps you resume work. Each source link takes you back to
the conversation behind it, with the relevant reply highlighted.

<p align="center">
  <img src="docs/images/project.png" alt="Project files and a brief showing current progress, decisions, next steps and recent sessions" width="100%">
</p>

<details>
<summary>See the conversation and recorded edit</summary>

![Conversation with a source reply highlighted and a requested code edit](docs/images/session.png)

Recorded tool calls show what the agent requested. Check the working tree to
confirm an edit was applied. File lists cover paths observed in your sessions.

</details>

## Connect your agent

Add One Memory to an MCP client that supports local stdio servers. Use the
absolute path to your installed binary.

```json
{
  "mcpServers": {
    "one-memory": {
      "command": "/absolute/path/to/memoryd",
      "args": ["serve"]
    }
  }
}
```

Your agent can call `search`, `recent`, `read` and `inventory`. Ask it to
find an earlier decision or retrieve the context for the file you are changing.

**Beta 1 imports Claude Code JSONL.** Other agents can query stored memory
through MCP. Integration discovery covers more tools than session import,
and detected entries may be inactive or cached.

## Choose what leaves your machine

Sync and local extracts work offline. Project intelligence starts **Off**.

Kilo review is optional for each project. You inspect the sanitized request
and approve each send. A batch can combine up to 100 short session excerpts,
each mapped back to its source by a temporary code.

Cloud providers can read approved text. Redaction can miss private information,
and free gateway limits still apply. Keep sensitive projects local.
[Read the privacy and batching guide](docs/web.md#project-intelligence).

The local database is unencrypted. Back it up before upgrading to schema v4.
Earlier binaries may reject the upgraded database.

---

<p align="center">
  <a href="https://github.com/Anujbr00/One-Memory/releases">Releases</a> ·
  <a href="docs/reference.md#commands">Commands</a> ·
  <a href="docs/reference.md#configuration">Configuration</a> ·
  <a href="docs/reference.md#development">Development</a>
</p>
