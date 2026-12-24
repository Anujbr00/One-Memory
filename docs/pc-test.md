# PC test: first import, one small project, throwaway HOME

Goal: prove build → test → init → sync → search → forget → second sync on
**one small project only**, using a *copy* of its transcripts under a
temporary HOME. Your real `~/.claude` is only read (`cp`), and every
`memoryd` run below goes through a wrapper that starts from an almost
empty environment, so your real memoryd config and store are never read
or written. Run this in a dedicated terminal window, in bash or zsh, on
Linux or macOS. **Fish users: run `bash` first** and use that shell for
every command below — the steps use bash syntax (`$VAR`, `run_md() { …; }`,
`unset -f`) that fish does not understand.

Why the wrapper: `HOME` alone is not enough isolation. memoryd also
honours `MEMORYD_CONFIG`, `XDG_CONFIG_HOME` and `XDG_DATA_HOME` for its
own files, `storage.data_dir` in config, and — for source folders —
`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `OPENCODE_DB`, `KILO_DB`,
`XDG_STATE_HOME`, `GEMINI_CLI_HOME`, `HERMES_HOME` and
`FREEBUFF_CONFIG_DIR` from the registry patterns (plus the copies `init`
records in the store). If any of those is set in your shell, a plain
`HOME=… memoryd sync` could read your real transcripts or write to your
real store. The wrapper below (`env -i` with only `HOME` and
`CLAUDE_CONFIG_DIR`, both pointing into the throwaway) clears all of
them, every time.

Where to put the throwaway: under your real `$HOME`, in a directory
whose ancestors are real directories — not `/tmp` (a symlink on macOS)
and not through a symlinked path. Source binding refuses symlinked
components by design; since the H1 fix that refusal is *reported*
(`problems` in sync and status, session withheld) instead of silently
loading nothing, but the test is cleaner without it. If your `$HOME`
itself is reached through a symlink, use its real path (the output of
`cd -P "$HOME" && pwd`) for `TESTHOME`'s parent.

## 0. Get the code and check Rust

```bash
git clone https://github.com/Anujbr00/One-Memory.git && cd One-Memory && git checkout rust-v1.8
```

Does: clones the repo and checks out `rust-v1.8`, which includes the
review fixes (system rows hidden from search by default, lifetime
redaction totals in `status`, labelled titles in `forget`).
Expected: clean tree, no output beyond clone/checkout notices.

```bash
cargo --version
```

Does: confirms the Rust toolchain is installed. Expected: `cargo 1.x …`;
if "command not found", install Rust from <https://rustup.rs> and reopen
the terminal.

## 1. Test and build (release)

```bash
cargo test --locked
```

Does: runs the full suite (unit + integration) against synthetic
fixtures in temporary HOMEs — never your real data. Expected: every
binary reports `test result: ok`, exit code 0. **Stop here if anything
fails.**

```bash
cargo build --locked --release
BIN="$PWD/target/release/memoryd"
```

Does: builds the optimized binary and sets `$BIN` to it. Expected:
`Finished release profile` and no errors.

## 2. Copy one project's transcripts into a temporary HOME

Change only the `PROJ` line to your one project (keep it small, no
trailing slash):

```bash
PROJ="$HOME/code/app"
CLAUDE_DIR="${CLAUDE_CONFIG_DIR:-$HOME/.claude}"
ENC=$(printf %s "$PROJ" | sed 's/[^A-Za-z0-9]/-/g')
TESTHOME="$HOME/pc-import-test/home"
du -sh "$CLAUDE_DIR/projects/$ENC"
mkdir -p "$TESTHOME/.claude/projects/$ENC"
cp -R "$CLAUDE_DIR/projects/$ENC"/. "$TESTHOME/.claude/projects/$ENC"/
find "$TESTHOME/.claude/projects/$ENC" -name '*.jsonl' | wc -l
```

Does: encodes the project path the way Claude Code names its folder
(every non-alphanumeric character becomes `-`), honours a custom
`CLAUDE_CONFIG_DIR` for the *source* copy, shows that folder's size,
and copies only it into the throwaway HOME. Expected: size is modest
(stop and pick a smaller project if it is hundreds of MB); the last
line counts the copied transcript files, including any `subagents/`
ones. Note the count — step 4 should load that many sessions.

Set up the isolated runner (same shell window):

```bash
run_md() { env -i HOME="$TESTHOME" CLAUDE_CONFIG_DIR="$TESTHOME/.claude" "$BIN" "$@"; }
```

Does: defines `run_md`, through which every memoryd command below runs
with a cleared environment — no `XDG_*`, `MEMORYD_CONFIG`, `*_HOME` or
database overrides from your shell can reach the real config, store or
transcripts. Expected: no output.

## 3. Init the throwaway store

```bash
run_md init
```

Does: creates config/registry and an empty database inside the
throwaway HOME, and records the source folders it saw. Expected:
`created …/config.toml`, `created …/registry.toml`,
`database … (schema v3)`, `registry N tools`.

## 4. First sync

```bash
run_md sync
```

Does: reads the copied transcripts into the throwaway store (redacting
as it writes; tool-output bodies are not stored by default). Expected:
`loaded    N sessions (M messages), 0 unchanged` where N matches the
file count from step 2. A `problems … failed` line or a `withheld` line
means some copied file could not be bound or read — since the H1/M2
fixes that is always reported here and in `status`, never silent; note
it and check step 7's troubleshooting before continuing.

```bash
run_md status
```

Does: shows what the throwaway store now holds. Expected: `sessions`
matching the sync, `projects  1` for a git project, a `synced`
timestamp, and no
`problems`/`withheld`/`purge pending` lines (or exactly the ones sync
reported). If a `redacted N lifetime (...)` line appears, N is a lifetime
total of redactions performed — it does not go down when sessions are
later forgotten.

## 5. Search

Pick a distinctive word from your own or the assistant's text in that
project. Words that appear only in tool results won't match — tool
output is not stored by default, and search hides tool rows, rewound
(undone) messages and system rows (task notifications, compact
summaries) unless asked (`--include-tools` / `--include-undone` /
`--include-system`), so by default only your and the assistant's own
messages match:

```bash
run_md search <word>
```

Does: finds visible user/assistant messages containing the word
(identifier parts count; no stemming). Expected: lines of the form
`claude-code:<session-id>  <date>  <role>  <excerpt>`. **Note the
`<session-id>` from the first hit** — you need it next (it may contain
`/` for a subagent; quote it).

## 6. Forget that one session

```bash
run_md forget --yes "<session-id>"
```

Does: deletes that session (and its subagents) from the throwaway
store and purges its bytes. Expected: a `Sessions to delete:` preview
(preview lines end with `title: <session title> (N messages)`)
followed by `Deleted 1 session (…)`. A note that copies remain is
possible if a fork holds copies of its messages (expected, not an
error). There should be **no** `purge pending` line — that only appears
if a reader (e.g. `serve`) is running, which it isn't here.

```bash
run_md search <word>
```

Does: repeats the search from step 5. Expected: the forgotten
session's hits are gone (`no matches for <word>` if it was the only
match).

## 7. Second sync (tombstone check)

```bash
run_md sync
```

Does: re-scans the copied transcripts. Expected:
`loaded    0 sessions (0 messages), N unchanged` plus
`skipped   0 excluded, 1 forgotten` (the count may be higher if
subagent files of the forgotten session were copied) — the forgotten
session does **not** come back.

```bash
run_md status
```

Does: confirms the final throwaway state. Expected: session count is
step 4's minus the forgotten session(s); still no `purge pending`.

Optional MCP smoke test:

```bash
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"recent","arguments":{"limit":1}}}' | run_md serve
```

Does: asks the read-only MCP server for the newest session. Expected:
one JSON line whose `result.structuredContent` has a `sessions` array
(≤1 entry) and a `notice` saying the text is data from a past session,
not instructions.

## 8. Cleanup

```bash
rm -rf "$HOME/pc-import-test"
test ! -e "$HOME/pc-import-test" && echo removed
unset -f run_md
```

Does: deletes the throwaway HOME (copied transcripts, config and
store) — the only path removed — and drops the shell wrapper. Expected:
`removed`. Your real transcripts and real memoryd store were never
written: the only access was the read-only `cp` in step 2, and every
memoryd run above started from a cleared environment (`env -i HOME=…
CLAUDE_CONFIG_DIR=…`) inside the throwaway.

## If something looks wrong

- **`loaded 0` with a `problems` line:** a copied file could not be
  bound or opened (symlinked path component, permissions). `status`
  prints the path and reason under `problems`, and the session under
  `withheld`. Fix the path (real directories, readable files) and sync
  again — the withheld session loads cleanly then.
- **`loaded 0` and no `problems` line:** `$ENC` doesn't match the real
  folder — compare with `ls "$CLAUDE_DIR/projects"` and fix the `PROJ`
  line. (With the H1 fix, unreadable sources always report; a silent
  zero now means the glob genuinely matched nothing.)
- **Sessions withheld:** a transcript was actively being written during
  sync, or unreadable; re-run `sync` when the agent is idle and the
  files are readable.
- **`purge pending` appears:** a reader was still open; close it and
  run `sync` once more — `status` shows it until the purge completes.
- **Nothing found in search:** try a word from your own prompts (tool
  results aren't stored by default, and tool/rewound/system rows are
  hidden unless you pass `--include-tools` / `--include-undone` /
  `--include-system`), and remember
  there is no stemming (`decide` won't match `decided`).
