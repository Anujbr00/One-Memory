"""Run the release UI against synthetic Claude transcripts in a disposable HOME."""
import datetime as dt
import json
import os
import random
import re
import subprocess
import tempfile
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
EXAMPLES = [
    ("one-memory", "Improve full-text search ranking", "src/db/read.rs", "Weight exact matches above identifier fragments"),
    ("orbit-api", "Add refresh token rotation", "auth/session.ts", "Invalidate the previous token when issuing a new pair"),
    ("prism-ui", "Refine keyboard navigation", "components/Menu.tsx", "Restore focus to the trigger when Escape closes the menu"),
    ("one-memory", "Trace context packet omissions", "src/budget.rs", "Report skipped messages at the size limit"),
    ("atlas-docs", "Document the sync workflow", "guides/sync.md", "Explain how missing source files affect session history"),
    ("relay-cli", "Handle retries during import", "cmd/import.go", "Cap the retry interval for slow connections"),
    ("orbit-api", "Validate session expiry", "auth/verify.ts", "Reject expired sessions before loading the profile"),
    ("prism-ui", "Polish the search field", "styles/input.css", "Keep the focus outline visible in high contrast mode"),
    ("one-memory", "Test redaction before indexing", "src/redact.rs", "Verify that search results omit sensitive values"),
]


def seed(home):
    now = dt.datetime.now(dt.timezone.utc)
    rng = random.Random(42)
    samples = list(EXAMPLES)
    for day in range(2, 362):
        if rng.random() < .32:
            for _ in range(rng.randint(1, 4)):
                project, title, path, goal = rng.choice(EXAMPLES)
                samples.append((project, title, path, goal, day))
    for i, sample in enumerate(samples):
        project, title, path, goal = sample[:4]
        root = home / "code" / project
        (root / ".git").mkdir(parents=True, exist_ok=True)
        folder = home / ".claude/projects" / re.sub("[^a-zA-Z0-9]", "-", str(root))
        folder.mkdir(parents=True, exist_ok=True)
        sid = str(uuid.uuid4())
        rows = [{"type": "custom-title", "customTitle": title}]
        parent = None
        minutes = [3,18,47,124,230,360,820,1400,1800][i] if i < 9 else sample[4]*1440+rng.randrange(1200)
        turns = [
            (goal, "Read", path, f"The relevant logic is in `{path}`. I’ll check how it behaves today."),
            ("What should we test?", "Read", "README.md", f"Add a regression test for this requirement — {goal.lower()}."),
        ]
        if i == 0:
            turns = [
                (goal, "Read", path, "Search currently gives both columns the same weight. That lets a partial identifier match outrank a direct match in the message."),
                ("How would you fix it?", "Read", "tests/sync.rs", "I’d give the message body ten times the weight of the identifier parts. Both types of matches would still appear."),
                ("Make that change and tell me what’s left.", "Edit", path, "Updated the ranking query in `src/db/read.rs`. Exact matches now carry more weight than identifier fragments. Tests are still pending.\nDecision: Use **10:1 weighting** for message text versus identifier parts.\nNext step: Compare an exact match for `search` with a split match for `search_index`."),
            ]
        for j, (prompt, action, filename, reply) in enumerate(turns):
            file = root / filename
            file.parent.mkdir(parents=True, exist_ok=True)
            data = {"file_path": filename}
            if action == "Edit":
                data.update(old_string="ORDER BY bm25(messages_fts)", new_string="ORDER BY bm25(messages_fts, 10.0, 1.0)")
            if not file.exists() or action == "Edit":
                file.write_text(data.get("new_string", goal)+"\n")
            call = f"call-{j}"
            for role, content in [
                ("user", prompt),
                ("assistant", [{"type": "tool_use", "name": action, "id": call, "input": data}]),
                ("user", [{"type": "tool_result", "tool_use_id": call, "content": "Example file"}]),
                ("assistant", [{"type": "text", "text": reply}]),
            ]:
                key = str(uuid.uuid4())
                stamp = now - dt.timedelta(minutes=minutes,
                                           seconds=(4*len(turns)-len(rows))*12)
                rows.append(dict(type=role, uuid=key, parentUuid=parent, sessionId=sid,
                                 timestamp=stamp.isoformat(timespec="milliseconds"), cwd=str(root),
                                 message=dict(role=role, content=content)))
                parent = key
        (folder / f"{sid}.jsonl").write_text("".join(json.dumps(row)+"\n" for row in rows))


if __name__ == "__main__":
    subprocess.run(["cargo", "build", "--locked", "--release"], cwd=ROOT, check=True)
    with tempfile.TemporaryDirectory(prefix="memory-demo-") as tmp:
        seed(Path(tmp))
        for args in [["init"], ["sync"], ["web", "--port", "0"]]:
            try:
                env = {"HOME": tmp}
                if args[0] == "web":
                    # Web reads real integration metadata, but the SQLite path stays isolated.
                    config = Path(tmp) / ".config/memoryd/config.toml"
                    config.write_text("[storage]\ndata_dir = " + json.dumps(tmp + "/.local/share/memoryd") + "\n")
                    env.update({key: os.environ[key] for key in (
                        "HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "CODEX_HOME",
                        "CLAUDE_CONFIG_DIR", "GEMINI_CLI_HOME", "HERMES_HOME", "FREEBUFF_CONFIG_DIR"
                    ) if key in os.environ})
                    env["MEMORYD_CONFIG"] = str(config)
                    env["DBUS_SESSION_BUS_ADDRESS"] = os.environ.get(
                        "DBUS_SESSION_BUS_ADDRESS", f"unix:path=/run/user/{os.getuid()}/bus"
                    )
                subprocess.run([ROOT / "target/release/memoryd", *args], cwd=tmp,
                               env=env, check=True)
            except KeyboardInterrupt:
                break
