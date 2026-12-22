#!/usr/bin/env python3
"""Leak test for probe.py.

Every name a real machine could contain (folders, keys, MCP servers, tables,
branches) carries "zqx": it may appear only in the private legend. Message
text, tool input and secrets carry "vwk": they must appear nowhere.

    python3 scripts/test_probe.py
"""

import json
import os
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

PROBE = Path(__file__).resolve().parent / "probe.py"
TASKS = ".config/Code/User/globalStorage/kilocode.kilo-code/tasks"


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


def database(path, tables):
    """tables: {name: (columns sql, [row, ...])}. Dict and list cells become JSON."""
    path.parent.mkdir(parents=True, exist_ok=True)
    db = sqlite3.connect(path)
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


def build(home):
    claude(home)
    codex(home)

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
                   ".gemini/tmp/chats"):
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
    def run_probe(cls, *args, **env):
        env = {"HOME": str(cls.home), "PATH": os.environ["PATH"], **env}
        done = subprocess.run([sys.executable, str(PROBE), *args], env=env,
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
            "~/.gemini (chats)",
        ):
            self.assertIn(expected, out)

    def test_credential_and_unrelated_files_are_not_opened(self):
        out = self.report.stdout
        for unread in ("sidecar auth.json", "sidecar credentials.json", "sidecar settings.json",
                       "JSON in account", "JSON in credential"):
            self.assertNotIn(unread, out)

    def test_environment_overrides_stay_hidden(self):
        claude(self.home, root="zqx-claude")
        codex(self.home, root="zqx-codex")
        opencode(self.home / "zqx-elsewhere/zqx.db")
        done = self.run_probe(CLAUDE_CONFIG_DIR=str(self.home / "zqx-claude"),
                              CODEX_HOME=str(self.home / "zqx-codex"),
                              OPENCODE_DB=str(self.home / "zqx-elsewhere/zqx.db"))
        self.assert_clean(done)
        self.assertIn("${OPENCODE_DB}: 1 file(s)", done.stdout)

    def test_legend_names_what_was_hidden_but_never_holds_text(self):
        legend = Path(self.tmp.name) / "legend.txt"
        done = self.run_probe("--legend", str(legend))
        self.assert_clean(done)
        hidden = legend.read_text()
        for name in ("zqxfield", ".zqxagent", "zqx_table", "ZqxCustomTool"):
            self.assertIn(name, hidden)
        self.assertNotIn("vwk", hidden)
        self.assertEqual(legend.stat().st_mode & 0o777, 0o600)


if __name__ == "__main__":
    unittest.main()
