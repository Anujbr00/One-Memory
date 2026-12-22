#!/usr/bin/env python3
"""Leak test for probe.py.

Every name a real machine could contain (folders, keys, MCP servers, tables,
branches) carries "zqx": it may appear only in the private legend. Message
text, tool input and secrets carry "vwk": they must appear nowhere.

    python3 scripts/test_probe.py
"""

import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from urllib.parse import unquote

PROBE = Path(__file__).resolve().parent / "probe.py"
TASKS = ".config/Code/User/globalStorage/kilocode.kilo-code/tasks"

try:
    from compression import zstd  # noqa: F401  (Python 3.14+)

    CAN_UNZSTD = True
except ImportError:
    CAN_UNZSTD = shutil.which("zstd") is not None

# Runs the probe and logs every file it opens: log path, then probe arguments.
AUDIT = """
import runpy, sys
log = open(sys.argv[1], "w")
def record(event, args):
    if event == "open":
        log.write(f"{args[0]}\\t{args[1]}\\t{args[2]}\\n")
    elif event == "sqlite3.connect":
        log.write(f"{args[0]}\\t\\t0\\n")
sys.addaudithook(record)
sys.argv = sys.argv[2:]
runpy.run_path(sys.argv[0], run_name="__main__")
"""

# The only kinds of file the probe has a reason to open.
SESSION_FILES = re.compile(
    r".*\.jsonl|.*\.db|.*\.zed\.json|.*\.meta\.json|.*/logs\.json"
    r"|.*/chats/(.*/)?(session-[^/]*|chat-messages|chat-meta|run-state)\.json"
    r"|.*/tasks/[^/]*/(api_conversation_history|ui_messages|task_metadata)\.json"
)


def write(home, name, *records, raw=None):
    """A .jsonl file gets one record per line; a .json file gets one value."""
    path = home / name
    path.parent.mkdir(parents=True, exist_ok=True)
    if raw is None and name.endswith(".jsonl"):
        raw = "".join(json.dumps(r) + "\n" for r in records)
    elif raw is None:
        raw = json.dumps(records[0])
    path.write_text(raw)
    return path


def database(path, tables, wal=False):
    """tables: {name: (columns sql, [row, ...])}. Dict and list cells become JSON."""
    path.parent.mkdir(parents=True, exist_ok=True)
    db = sqlite3.connect(path)
    if wal:
        db.execute("PRAGMA journal_mode=WAL")
    for name, (columns, rows) in tables.items():
        db.execute(f'CREATE TABLE "{name}" ({columns})')
        for row in rows:
            cells = [json.dumps(c) if isinstance(c, (dict, list)) else c for c in row]
            db.execute(f'INSERT INTO "{name}" VALUES ({",".join("?" * len(cells))})', cells)
    db.commit()
    db.close()


def claude(home, root=".claude"):
    project = f"{root}/projects/-home-zqxuser-zqxclient"
    mcp = "mcp__zqxserver__zqxlookup"
    write(
        home,
        f"{project}/11111111-2222-3333-4444-555555555555.jsonl",
        {"type": "user", "cwd": "/home/zqxuser/zqxclient", "gitBranch": "zqxbranch",
         "message": {"role": "user", "content": "vwk fix the invoice"}},
        {"type": "assistant", "message": {"role": "assistant", "model": "zqx-model", "stop_reason": "tool_use",
         "content": [{"type": "text", "text": "vwk sure"},
                     {"type": "tool_use", "name": "Bash", "input": {"command": "vwk"}},
                     {"type": "tool_use", "name": mcp, "input": {"zqx_customer": "vwk"}},
                     {"type": "tool_use", "name": "ZqxCustomTool", "input": {}}]}},
        {"type": "user", "toolUseResult": {
            "type": "zqxinvoice", "status": "zqxoverdue", "kind": "zqxkind", "zqxfield": "vwk",
            "mcpServers": {"zqx_prod_db": {"env": {"ZQX_API_KEY": "vwk-secret"}}},
            "fileTree": {"zqx-billing": {}, "zqx-portal": {"zqxdeeper": 1}},
            "headers": {"X-Zqx-Token": "vwk"},
            "byPath": {"/home/zqxuser/zqxclient/a.py": {"zqxinner": 1}},
            "byId": {"zqx1234567": "vwk"}}},
        {"type": "zqxtype", "role": "zqxrole", "subtype": "zqxsub", "variant": "zqxvariant",
         "stop_reason": "zqxstop", "note": {"type": {"zqxnested": "vwk"}, "name": "zqxname"}},
    )
    with open(home / project / "11111111-2222-3333-4444-555555555555.jsonl", "a") as f:
        f.write("zqx vwk not json {\n")
    # Files next to a session that the probe has no reason to open.
    write(home, f"{project}/zqx-notes.json", {"zqxkey": "vwk"})
    os.symlink("/nonexistent/zqxgone", home / project / "zqxbroken.jsonl")
    write(home, f"{root}/zqx-scratch/todo.md", raw="vwk")
    write(home, f"{root}/zqx-todo.md", raw="vwk")
    write(home, f"{root}/settings.json", {"env": {"ZQX": "vwk"}})


def codex(home, root=".codex"):
    write(
        home,
        f"{root}/sessions/2026/12/22/rollout-2026-12-22T10-00-00-zqxthread.jsonl",
        {"type": "session_meta", "payload": {
            "id": "zqx", "cwd": "/home/zqxuser/zqxclient", "originator": "zqxoriginator",
            "model_provider": "zqxprovider", "history_mode": "paginated", "agent_nickname": "zqxnick",
            "git": {"repository_url": "https://example.com/zqxorg/zqxrepo", "branch": "zqxbranch"},
            "dynamic_tools": [{"name": "zqxdynamic", "description": "vwk"}]}},
        {"type": "response_item", "payload": {"type": "function_call", "name": "shell",
                                              "arguments": '{"command": "vwk"}'}},
        {"type": "response_item", "payload": {"type": "function_call", "name": "zqxcrm.zqxlookup",
                                              "arguments": "vwk"}},
    )


def opencode(path):
    database(path, {
        "session": ("id text, directory text, title text, summary_diffs text",
                    [("zqx", "/home/zqxuser/zqxclient", "vwk title", [{"file": "zqx.py", "additions": 1}])]),
        "message": ("id text, session_id text, data text",
                    [("m", "zqx", {"role": "assistant", "providerID": "zqxprovider", "agent": "zqxagent",
                                   "path": {"cwd": "/home/zqxuser/zqxclient"}})]),
        "part": ("id text, data text",
                 [("p", {"type": "tool", "tool": "bash",
                         "state": {"status": "completed", "input": {"command": "vwk"}, "output": "vwk"}}),
                  ("q", {"type": "tool", "tool": "zqxmcp_zqxtool", "state": {"status": "zqxstatus"}})]),
        "account": ("id text, email text, data text",
                    [("a", "vwk@example.com", {"zqx": "vwk", "refresh": "vwk"})]),
        "credential": ("id text, value text", [("c", {"type": "oauth", "key": "vwk"})]),
        "zqx_table": ("zqx_column zqxtype, data text", [(1, {"zqx": "vwk"})]),
    })


def zstd_frame(data):
    """A valid zstd frame that stores data uncompressed, in one raw block."""
    return (b"\x28\xb5\x2f\xfd\xa0" + len(data).to_bytes(4, "little")
            + (len(data) << 3 | 1).to_bytes(3, "little") + data)


def gemini(home):
    project = ".gemini/tmp/zqxclient"
    write(
        home,
        f"{project}/chats/session-2026-12-22T10-00-zqxshort.jsonl",
        {"sessionId": "zqxsession", "projectHash": "zqxhash", "startTime": "2026-12-22T10:00:00Z",
         "kind": "main", "directories": ["/home/zqxuser/zqxclient"]},
        {"id": "zqx1", "type": "user", "content": [{"text": "vwk"}]},
        {"id": "zqx2", "type": "gemini", "content": "vwk", "model": "zqx-model",
         "thoughts": [{"subject": "vwk", "description": "vwk"}],
         "tokens": {"input": 1, "output": 2, "cached": 0, "total": 3},
         "toolCalls": [
             {"id": "zqx3", "name": "run_shell_command", "status": "success",
              "args": {"command": "vwk", "zqx_param": "vwk"},
              "result": [{"functionResponse": {"name": "run_shell_command",
                                               "response": {"output": "vwk"}}}],
              "resultDisplay": {"fileDiff": "vwk", "fileName": "zqx.py"}},
             {"name": "mcp_zqxserver_zqxtool", "args": {}, "status": "zqxstatus"},
             {"name": "zqx_custom", "args": {}},
         ]},
        {"$set": {"summary": "vwk", "memoryScratchpad": {
            "touchedPaths": ["zqx.py"], "validationStatus": "passed"}}},
        {"$rewindTo": "zqx1"},
    )
    write(home, f"{project}/chats/session-2026-01-01T10-00-zqxold.json",
          {"sessionId": "zqx", "messages": [{"type": "user", "content": "vwk"}]})
    write(home, f"{project}/chats/zqxparent/zqxsubagent.jsonl",
          {"sessionId": "zqxsubagent", "kind": "subagent", "subagentMetadata": {
              "agentName": "zqxagent", "objective": "vwk", "terminateReason": "GOAL"}})
    write(home, f"{project}/logs.json",
          [{"sessionId": "zqx", "messageId": 0, "type": "user", "message": "vwk"}])
    write(home, f"{project}/.project_root", raw="/home/zqxuser/zqxclient")
    for name in ("oauth_creds.json", "google_accounts.json", "mcp-oauth-tokens.json",
                 "settings.json"):
        write(home, f".gemini/{name}", {"zqxsecretkey": "vwk"})
    write(home, ".gemini/.env", raw="GEMINI_API_KEY=vwk")


def antigravity(home):
    root = ".gemini/antigravity-cli"
    logs = f"{root}/brain/zqx-conversation/.system_generated/logs"
    reply = {
        "step_index": 1, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
        "thinking": "vwk", "model": "zqx-model",
        "tool_calls": [
            {"name": "run_command", "args": {"CommandLine": "vwk", "Cwd": "/home/zqxuser"}},
            {"name": "call_mcp_tool", "args": {
                "ServerName": "zqxserver", "ToolName": "zqxtool", "Arguments": {"zqx_arg": "vwk"}}},
        ],
    }
    write(home, f"{logs}/transcript.jsonl",
          {"step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT", "status": "DONE",
           "content": "vwk"},
          reply,
          {"step_index": 2, "source": "ZqxSource", "type": "ZQX_STEP", "status": "zqxstatus"})
    write(home, f"{logs}/transcript_full.jsonl", {**reply, "truncated_fields": ["content"]})
    write(home, f"{root}/brain/zqx-conversation/task.md", raw="vwk")
    database(home / root / "conversations/zqx-conversation.db", {
        "steps": ("idx integer, step_type integer, step_payload blob", [(0, 1, b"\n\x03vwk")]),
        "zqx_table": ("data text", [({"zqx": "vwk"},)]),
    })
    write(home, f"{root}/conversations/zqxold.pb", raw="zqx vwk")
    database(home / root / "conversation_summaries.db", {
        "conversation_summaries": (
            "conversation_id text, title text, workspace_uris text, zqx_column text",
            [("zqx", "vwk", ["file:///home/zqxuser/zqxclient"], "vwk")]),
    })
    write(home, f"{root}/settings.json", {"zqxsecretkey": "vwk"})


def hermes(home, root=".hermes"):
    def call(name):
        return {"id": "zqx", "type": "function",
                "function": {"name": name, "arguments": '{"command": "vwk"}'}}

    parts = [{"type": "text", "text": "vwk"}, {"type": "image_url", "image_url": {"url": "vwk"}}]
    tables = {
        "sessions": (
            "id text primary key, source text, cwd text, title text, origin_json text",
            [("zqx", "zqxplatform", "/home/zqxuser/zqxclient", "vwk",
              {"platform": "zqxplatform", "chat_id": "zqx", "user_name": "zqxperson"})]),
        "messages": (
            "id integer primary key, session_id text, role text, content text, tool_calls text",
            [(1, "zqx", "assistant", "\x00json:" + json.dumps(parts),
              [call("terminal"), call("mcp__zqxserver__zqxtool"), call("zqxplugin_tool")])]),
        "gateway_routing": ("session_key text, entry_json text",
                            [("agent:zqx:telegram:dm:1", {"zqxroute": "vwk"})]),
    }
    for folder in (root, f"{root}/profiles/zqxprofile"):
        database(home / folder / "state.db", tables, wal=True)
        db = sqlite3.connect(home / folder / "state.db")
        db.execute("CREATE VIRTUAL TABLE messages_fts USING fts5(content)")
        db.commit()
        db.close()
    write(home, f"{root}/auth.json", {"zqxsecretkey": "vwk"})
    write(home, f"{root}/.env", raw="ZQX_KEY=vwk")
    write(home, f"{root}/config.yaml", raw="zqxsecretkey: vwk")
    write(home, f"{root}/memories/MEMORY.md", raw="vwk")
    write(home, f"{root}/sessions/sessions.json", {"agent:zqx": {"zqxsecretkey": "vwk"}})
    (home / root / "zqx-plugins").mkdir()


def zed(home, data=".local/share"):
    tool_input = {"type": "json", "value": {"command": "vwk", "cd": "zqx"}}
    thread = {
        "title": "vwk", "version": "0.3.0",
        "messages": [
            {"User": {"id": "zqxmessage", "content": [
                {"Text": "vwk"},
                {"Mention": {"uri": {"File": {"abs_path": "/home/zqxuser/a.py"}}, "content": "vwk"}},
            ]}},
            {"Agent": {
                "content": [
                    {"Thinking": {"text": "vwk", "signature": "vwk"}},
                    {"ToolUse": {"id": "toolu_zqxA", "name": "terminal", "raw_input": "vwk",
                                 "input": tool_input}},
                    {"ToolUse": {"id": "toolu_zqxB", "name": "zqx_server_tool", "input": tool_input}},
                ],
                "tool_results": {"toolu_zqxA": {
                    "tool_use_id": "toolu_zqxA", "tool_name": "terminal", "is_error": False,
                    "content": [{"Text": "vwk"}], "output": {"zqxkey": "vwk"}}},
            }},
            "Resume",
        ],
        "request_token_usage": {"zqxmessage": {"input_tokens": 1}},
        "initial_project_snapshot": {"worktree_snapshots": [{
            "worktree_path": "/home/zqxuser/zqxclient",
            "git_state": {"remote_url": "https://example.com/zqxorg/zqxrepo",
                          "current_branch": "zqxbranch"}}]},
        "model": {"provider": "zqxprovider", "model": "zqx-model"},
    }
    compacted = {"title": "vwk", "messages": [{"Compaction": {"Summary": "vwk"}}],
                 "subagent_context": {"parent_thread_id": "zqx", "depth": 1}}
    database(home / data / "zed/threads/threads.db", {"threads": (
        "id text primary key, summary text, data_type text, data blob, folder_paths text",
        [("zqx1", "vwk", "json", json.dumps(thread).encode(), "/home/zqxuser/zqxclient"),
         ("zqx2", "vwk", "zstd", zstd_frame(json.dumps(compacted).encode()), None)],
    )}, wal=True)
    # Zed's app database holds editor buffers: never opened.
    database(home / data / "zed/db/0-stable/db.sqlite",
             {"zqx_editors": ("contents text", [("vwk",)])})
    write(home, f"{data}/zed/conversations/zqx vwk title - 1.zed.json",
          {"zed": "context", "version": "0.4.0", "text": "vwk", "summary": "vwk",
           "messages": [{"start": 0, "metadata": {"role": "user", "status": "Done"}}]})
    write(home, ".config/zed/settings.json", {"zqxsecretkey": "vwk"})


def build(home):
    claude(home)
    codex(home)
    gemini(home)
    antigravity(home)
    hermes(home)
    zed(home)

    data = home / ".local/share/opencode"
    opencode(data / "opencode-zqxchannel.db")
    write(home, ".local/share/opencode/auth.json", {"zqxgateway": {"type": "api", "key": "vwk-key"}})
    (data / "zqx-dir").mkdir()
    write(home, ".local/share/kilo/kilo.db", raw="zqx vwk this is not a database")

    write(home, f"{TASKS}/zqxtask/api_conversation_history.json",
          [{"role": "user", "content": [{"type": "text", "text": "vwk"}]}])
    write(home, f"{TASKS}/zqxtask/ui_messages.json",
          [{"ts": 1, "type": "say", "say": "text", "text": "vwk"}, {"ts": 2, "type": "ask", "ask": "zqxask"}])
    write(home, f"{TASKS}/zqxtask/task_metadata.json",
          {"files_in_context": [{"path": "zqx/a.py", "record_state": "active"}]})
    write(home, f"{TASKS}/zqxtask/zqx-private.json", {"zqxkey": "vwk"})

    chat = ".config/manicode/projects/zqxproject/chats/2026-12-22T10-00-00.000Z"
    write(home, f"{chat}/chat-messages.json",
          [{"id": "1", "variant": "ai", "content": "vwk",
            "blocks": [{"type": "tool", "toolName": "read_files", "input": {"paths": ["zqx.py"]}}]}])
    write(home, f"{chat}/run-state.json", {"sessionState": {"fileContext": {
        "fileTokenScores": {"zqx.py": {"zqxSymbol": 1}},
        "knowledgeFiles": {"zqx.md": "vwk"},
        "customToolDefinitions": {"zqx_tool": {"description": "vwk"}}}}})
    write(home, ".config/manicode/credentials.json", {"zqx": "vwk"})

    project = ".commandcode/projects/home-zqxuser-zqxclient"
    write(home, f"{project}/abc.jsonl", {"type": "header", "id": "zqx", "cwd": "/home/zqxuser/zqxclient"})
    write(home, f"{project}/abc.meta.json", {"title": "vwk", "model": "zqx-model"})

    for folder in (".zqxagent/sessions", ".config/zqxcorp/chats", ".local/share/zqx-tool/threads",
                   ".goose/sessions"):
        (home / folder).mkdir(parents=True)
    locked = home / ".zqxlocked"
    (locked / "sessions").mkdir(parents=True)
    locked.chmod(0)
    return locked


class ProbeLeaks(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.home = Path(cls.tmp.name) / "home-zqxuser"
        cls.locked = build(cls.home)
        cls.report = cls.run_probe()

    @classmethod
    def tearDownClass(cls):
        cls.locked.chmod(0o700)
        cls.tmp.cleanup()

    @classmethod
    def run_probe(cls, *args, home=None, audit=None, **env):
        env = {"HOME": str(home or cls.home), "PATH": os.environ["PATH"], **env}
        script = ["-c", AUDIT, str(audit), str(PROBE)] if audit else [str(PROBE)]
        done = subprocess.run([sys.executable, *script, *args], env=env,
                              capture_output=True, text=True, timeout=60)
        return done

    def assert_clean(self, done):
        text = (done.stdout + done.stderr).lower()
        for marker in ("zqx", "vwk"):
            leaked = sorted({line.strip() for line in text.splitlines() if marker in line})
            self.assertEqual(leaked, [], f"{marker!r} reached the output")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(done.stderr, "")

    def test_nothing_leaks(self):
        self.assert_clean(self.report)

    def test_structure_is_still_reported(self):
        out = self.report.stdout
        for expected in (
            "## Claude Code",
            "message.content[].type: str  {text, tool_use",
            "Bash",
            "mcp__<server>__<tool>",
            "payload.history_mode: str  {paginated}",
            "payload.git.repository_url: str",
            "table session (1 rows): id text, directory text, title text, summary_diffs text",
            "JSON in part.data:",
            "state.input.command: str",
            "say: str  {text}",
            "files_in_context[].record_state: str  {active}",
            "read_files",
            "sidecar ui_messages.json",
            "sidecar run-state.json",
            "sidecar <session>.meta.json",
            "~/.goose (sessions)",
        ):
            self.assertIn(expected, out)

    def section(self, name):
        return self.report.stdout.split(f"## {name} (")[1].split("\n## ")[0]

    def assert_section(self, name, *expected):
        out = self.section(name)
        for line in expected:
            self.assertIn(line, out)

    def test_gemini_structure(self):
        self.assert_section(
            "Gemini CLI",
            "chats/*.jsonl: 1 file(s)",
            "chats/*/*.jsonl: 1 file(s)",
            "sidecar logs.json",
            "type: str  {gemini, user}",
            "toolCalls[].name: str  {run_shell_command, mcp_<server>_<tool>, <tool",
            "toolCalls[].args.command: str",
            "toolCalls[].result[].functionResponse.response.output: str",
            "toolCalls[].resultDisplay.fileDiff: str",
            "thoughts[].subject: str",
            "$set.memoryScratchpad.validationStatus: str  {passed}",
            "$rewindTo: str",
            "kind: str  {subagent}",
            "subagentMetadata.terminateReason: str  {GOAL}",
        )

    def test_antigravity_structure(self):
        self.assert_section(
            "Google Antigravity",
            "~/.gemini/antigravity-cli/conversations/*.db: 1 file(s)",
            "sidecar transcript_full.jsonl",
            "sidecar conversation_summaries.db",
            "source: str  {MODEL, USER_EXPLICIT",
            "type: str  {PLANNER_RESPONSE, USER_INPUT",
            "tool_calls[].name: str  {call_mcp_tool, run_command}",
            "tool_calls[].args.CommandLine: str",
            "truncated_fields: list",
            "table steps (1 rows): idx integer, step_type integer, step_payload blob",
            "table conversation_summaries (1 rows): conversation_id text, title text, workspace_uris text",
            "conversations: 2 entries (+2 not named: 1 .db, 1 .pb)",
        )
        self.assertNotIn("JSON in", self.section("Google Antigravity"))

    def test_hermes_structure(self):
        self.assert_section(
            "Hermes Agent",
            "~/.hermes}/profiles/*/state.db: 1 file(s)",
            "table sessions (1 rows): id text, source text, cwd text, title text, origin_json text",
            "JSON in sessions.origin_json:",
            "chat_id: str",
            "JSON in messages.content:",
            "[].image_url.url: str",
            "JSON in messages.tool_calls:",
            "[].function.name: str  {terminal, mcp__<server>__<tool>, <tool",
            "table gateway_routing (1 rows): session_key text, entry_json text",
            "table messages_fts (",
        )
        self.assertNotIn("JSON in gateway_routing", self.report.stdout)
        self.assertNotIn("messages_fts_data", self.section("Hermes Agent"))

    def test_zed_structure(self):
        self.assert_section(
            "Zed",
            "table threads (2 rows): id text, summary text, data_type text, data blob, folder_paths text",
            "JSON in threads.data:",
            "messages[].User.content[].Mention.uri.File.abs_path: str",
            "messages[].Agent.content[].Thinking.signature: str",
            "messages[].Agent.content[].ToolUse.name: str  {terminal, <tool",
            "messages[].Agent.content[].ToolUse.input.value.command: str",
            "messages[].Agent.tool_results.<key>.tool_name: str  {terminal}",
            "request_token_usage.<key>.input_tokens: int",
            "initial_project_snapshot.worktree_snapshots[].git_state.current_branch: str",
        )
        compacted = ("messages[].Compaction.Summary: str" if CAN_UNZSTD
                     else "1 zstd value(s) not read (needs Python 3.14+ or zstd)")
        self.assertIn(compacted, self.section("Zed"))
        self.assert_section("Zed (text threads)", "messages[].metadata.role: str  {user}")

    def test_only_session_files_are_opened_and_nothing_changes(self):
        def snapshot():
            return {
                path: (info.st_size, info.st_mtime_ns)
                for folder, _, names in os.walk(self.home)
                for path in [folder, *(os.path.join(folder, n) for n in names)]
                if (info := os.lstat(path))
            }

        log = Path(self.tmp.name) / "opened.txt"
        before = snapshot()
        done = self.run_probe(audit=log)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(snapshot(), before, "the probe changed something under HOME")

        opened = set()
        for line in log.read_text().splitlines():
            path, mode, flags = line.split("\t")
            if path.startswith("file:"):  # sqlite3.connect
                path = unquote(path.removeprefix("file:").split("?")[0])
            if path.startswith(f"{self.home}/"):
                opened.add(path.removeprefix(f"{self.home}/"))
                self.assertFalse(set("wax+") & set(mode), path)
                self.assertFalse(int(flags) & (os.O_WRONLY | os.O_RDWR | os.O_CREAT), path)
        self.assertEqual(sorted(p for p in opened if not SESSION_FILES.fullmatch(p)), [])
        for expected in (".gemini/tmp/zqxclient/logs.json",
                         ".gemini/antigravity-cli/conversation_summaries.db",
                         ".hermes/state.db", ".local/share/zed/threads/threads.db"):
            self.assertIn(expected, opened)

    def test_reads_a_database_that_is_in_use(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / ".local/share/opencode/opencode.db"
            database(path, {"session": ("id text", [("zqx",)])}, wal=True)
            writer = sqlite3.connect(path)
            writer.execute("INSERT INTO session VALUES ('zqy')")
            writer.commit()  # in the -wal file only
            done = self.run_probe(home=tmp)
            writer.close()
        self.assertIn("table session (2 rows)", done.stdout)

    def test_credential_and_unrelated_files_are_not_opened(self):
        out = self.report.stdout
        for unread in ("sidecar auth.json", "sidecar credentials.json", "sidecar settings.json",
                       "JSON in account", "JSON in credential"):
            self.assertNotIn(unread, out)

    def test_environment_overrides_stay_hidden(self):
        claude(self.home, root="zqx-claude")
        codex(self.home, root="zqx-codex")
        opencode(self.home / "zqx-elsewhere/zqx.db")
        gemini(self.home / "zqx-gemini")
        hermes(self.home, root="zqx-hermes")
        zed(self.home, data="zqx-data")
        done = self.run_probe(CLAUDE_CONFIG_DIR=str(self.home / "zqx-claude"),
                              CODEX_HOME=str(self.home / "zqx-codex"),
                              OPENCODE_DB=str(self.home / "zqx-elsewhere/zqx.db"),
                              GEMINI_CLI_HOME=str(self.home / "zqx-gemini"),
                              HERMES_HOME=str(self.home / "zqx-hermes"),
                              XDG_DATA_HOME=str(self.home / "zqx-data"))
        self.assert_clean(done)
        for found in ("${OPENCODE_DB}: 1 file(s)",
                      "${GEMINI_CLI_HOME:-~}/.gemini/tmp/*/chats/*.jsonl: 1 file(s)",
                      "${HERMES_HOME:-~/.hermes}/state.db: 1 file(s)",
                      "${XDG_DATA_HOME:-~/.local/share}/zed/threads/threads.db: 1 file(s)"):
            self.assertIn(found, done.stdout)

    def test_legend_names_what_was_hidden_but_never_holds_text(self):
        legend = Path(self.tmp.name) / "legend.txt"
        done = self.run_probe("--legend", str(legend))
        self.assert_clean(done)
        hidden = legend.read_text()
        for name in ("zqxfield", ".zqxagent", "zqx_table", "ZqxCustomTool", "zqx_param",
                     "zqx_custom", "ZqxSource", "zqxplugin_tool", "zqx_server_tool",
                     "zqx_column", "zqx-plugins"):
            self.assertIn(name, hidden)
        self.assertNotIn("vwk", hidden)
        # Keys that exist only in credential, settings and app-state files.
        for unopened in ("zqxsecretkey", "zqxroute", "zqx_editors"):
            self.assertNotIn(unopened, hidden)
        self.assertEqual(legend.stat().st_mode & 0o777, 0o600)


if __name__ == "__main__":
    unittest.main()
