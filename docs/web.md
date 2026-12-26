# One Memory web UI

Run `memoryd web` or `cargo run --locked --release -- web` from the checkout.
Open the private link printed in the terminal. The default port is chosen
automatically. Use `--port` for a stable port. Both builds embed all assets
and require no JavaScript package manager. The UI runs at `/` and JSON
health information is available at `/health`. Starting the server does not
initialize or sync memory. Refresh after running `memoryd sync`.

For an isolated demo run `python scripts/demo.py` from the repository root.
Ctrl+C stops the demo and removes its temporary home.

The launcher generates synthetic Claude Code JSONL files inside a temporary
HOME and runs init and sync there. Only the web process uses your actual home
for inventory discovery. Its config pins the SQLite database to the temporary
directory. No real session files are synced by the demo.
The web process listens on a random loopback port. Keep the launch link private.
Its fragment supplies the per-launch token. The UI removes the fragment,
keeps the token in session storage for that tab and sends X-Memoryd-Token
on API calls. It renders transcript content as text.

## Project intelligence

Every project starts **Off**. Open **Intelligence**, select a project and save a mode.
Saving a setting opens the database for writing and applies migration 0004 if
needed. This adds project permissions and summary invalidation. Use the updated
binary for subsequent commands against that database.

- **Off** hides saved briefs and stops processing. Existing briefs remain stored.
- **Local only** builds extracts from the first user goal and last assistant
  reply. This is text extraction without a model. Enabling it processes existing
  visible sessions. Sync refreshes changed sessions locally.
- **Review with Kilo** keeps that local behavior and enables a manual preview.
  Select the goal, last reply or both. Review the complete JSON, confirm that it
  contains no sensitive information and click **Send once to Kilo**. The
  single-use receipt expires after five minutes or a database revision change.
  A valid result replaces that session's extract and includes decisions and tasks.
  Changes after sending can prevent storage but cannot recall the request.

The server uses /usr/bin/curl and HTTPS to contact Kilo Auto Free with no API
key. There is no automatic retry, paid fallback or network call during sync.
Kilo and upstream providers receive readable text. See the
[free-provider data warning](https://kilo.ai/docs/getting-started/using-kilo-for-free).
Masking is heuristic. Do not approve confidential data. Keep the web token private.
A client with the token can change permissions, request a preview and confirm
a transfer. The confirmation UI assumes a trusted local client.

Only visible, non-undone user and assistant text is eligible. Tool calls and
results are excluded. Each outgoing excerpt is limited to 650 characters.
The project context packet uses recent briefs. MCP clients can pass
`include_brief: true` to `read`. Treat model output as untrusted and check
the original conversation before acting. Forgetting a session removes its
local derived brief, but cannot remove copies held by external providers.

### Batch summaries

Use **Intelligence → Batch summaries** for multiple projects or the batch
button inside one enabled project. The queue shows eligible local extracts,
newest first. Sessions with a current AI brief are skipped. Select up to
100 entries on one page and review the masked excerpts and exact body.
Changing the selection invalidates the displayed preview. Confirm once for
one outbound request. No automatic splitting, retries or paid fallback.

A code such as `P01S003` identifies a project and session within the request.
The ID mapping stays local. Codes do not hide the text from the provider.
All sessions in a batch share a model context, so do not combine projects
that require isolation. Responses can contain factual mistakes even when
the codes match. Check the original session before relying on a brief.

The maximum body is 48,000 bytes. A shared excerpt budget of 36,000 bytes
shortens large batches. Output is capped at 8,192 tokens or less. These are
local limits, not a guarantee of model capacity. The gateway may reject or
truncate a large batch. Smaller batches retain more detail. Complete valid
results are saved together by ID. Missing or malformed lines stay pending.
Duplicate or unknown IDs invalidate the response. Changing the memory
revision before saving discards the result.

## Agent inventory

The authenticated GET /api/inventory and the stdio MCP tool `inventory`
share one local scanner. In an MCP client, call `inventory` with no arguments
for totals or pass `{"category":"skills","offset":0,"limit":20}` to page through
names. Advance by the number of entries returned. Categories are tools, mcp,
skills and plugins. This works before initialization. Other MCP tools are
`search`, `recent` and `read`. The MCP tab supplies a JSON client example for
the current executable. It does not modify your client configuration.

Registry matches mean a detection path exists. Configured servers can be
disabled or offline. Skills and MCP entries are grouped by name. Plugin IDs
include marketplace qualifiers when present. Cached entries count toward
totals. Use the filters to inspect their origins. The scanner reads user-level
Codex, Claude Code, OpenCode and Gemini CLI settings, shared agent skill
folders and supported local plugin layouts. Project-only settings, other
clients, remote marketplaces and runtime tool lists are outside this scan.
No server is launched. Server URLs, arguments, environment and skill bodies
are excluded from the inventory. Keep these endpoints private because names
can identify local software.

## Exploring sessions

Overview shows recent sessions, project counts and the agent inventory. Choose
30, 60 or 90 days and select Sessions or Messages to plot a rolling seven-day
count. The headline totals cover the selected period. Activity shows the UTC
calendar. Projects includes a name filter. Projects links each repository to its latest visible session.
The project brief cites recent assistant replies and available AI briefs from up to five visible sessions. Explicit decision and task labels populate the corresponding sections. Recent sessions appear below About.
Open a project to browse its recorded paths, follow the history icon beside a
file, or select a filename to open its containing folder in the desktop file
manager. The authenticated POST /api/reveal checks visible project
membership and resolves a unique local folder before calling FileManager1
through gdbus. The desktop needs a running session bus and file manager.

A session separates conversation from tool requests and results. Edit previews
use recorded old and new strings. They cannot establish whether an edit was
applied. Some tools omit input or output and the database holds no full Git
diff. File lists cover observed paths only.

Use Ctrl+K or Cmd+K to search. Try “ranking”, open a result, then preview
the session handoff. Context packets link back to the messages used as evidence.

## Data flow and limits

The registry describes multiple tools. Only claude-jsonl currently has an
ingestion adapter in adapters::for_format. Sync binds sources, applies privacy
policy, and writes redacted records to SQLite. Migrations 0001 through 0003
define the store, tombstones, policy epoch, quarantine and FTS5 index.
The browser uses the HTTP API alongside the separate stdio MCP interface.
Reads use the shared lock and read-only store. The server scans outgoing strings
again. Storage totals can include withheld records. Retrieval requires complete,
current-policy, non-quarantined sessions.

| API under /api | UI behavior |
| --- | --- |
| overview, system | Storage totals, sync time, source health, redactions and registry |
| batch | Eligible sessions in review-enabled projects, 100 per page |
| intelligence/settings, intelligence/preview, intelligence/send | Authenticated POST actions for permissions, masking and approved inference |
| projects, project | Project identity, paths and up to 200 sessions and files each |
| sessions, session | Filtered pages, transcript, file touches and subagents |
| search | BM25 over full text and identifier parts, top 100 matches, optional tool, system and undone rows |
| files, file | Paginated paths with total and optional project-scoped timeline |
| context, handoff | Backend-generated text, evidence and clipboard copy |
| activity | Latest 366 active UTC days by session end, start or ingestion time, with visible session and message counts |

Use refresh to pick up changes from other processes. File and session lists still aggregate or filter in memory before
pagination. Large stores may take longer to load.
