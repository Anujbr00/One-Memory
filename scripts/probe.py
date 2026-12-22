#!/usr/bin/env python3
"""Report the *structure* of your agents' session stores, to write adapters from.

It prints file counts, sizes, JSON key names and SQLite table layouts. It never
prints message text, file contents or paths below a tool's folder. The only
values shown are short labels in fields like `type` and `role` (and tool names
such as `Bash`). Read the output before sharing it.

    python3 scripts/probe.py > probe.txt      # Python 3.11+, standard library only
"""

import glob
import json
import os
import re
import sqlite3
import time
import tomllib
from pathlib import Path
from urllib.parse import quote

HOME = os.path.expanduser("~")
REGISTRY = Path(__file__).resolve().parent.parent / "config" / "registry.toml"
LABEL_KEYS = {"type", "role", "subtype", "kind", "status", "stop_reason", "variant"}
LABEL = re.compile(r"[A-Za-z][A-Za-z0-9_.:-]{0,40}")
KEY = re.compile(r"[$@]?[A-Za-z_][A-Za-z0-9_-]{0,40}")
ID_LIKE = re.compile(r"[0-9a-fA-F-]{16,}|.*\d{6,}.*")
TOOL_CALLS = {"tool_use", "function_call", "tool-call", "tool_call", "custom_tool_call"}
MAX_BYTES = 20_000_000


def expand(pattern):
    """~ and ${VAR:-default}, as memoryd does; None if a needed variable is unset."""
    missing = False

    def value(m):
        nonlocal missing
        if os.environ.get(m[1]):
            return glob.escape(os.environ[m[1]])
        if m[2] is None:
            missing = True
        return m[2] or ""

    var = re.compile(r"\$\{(\w+)(?::-([^{}$]*))?\}")
    while var.search(pattern):
        pattern = var.sub(value, pattern)
    if pattern == "~" or pattern.startswith("~/"):
        pattern = glob.escape(HOME) + pattern[1:]
    pattern = pattern.replace("/~/", f"/{glob.escape(HOME)}/")
    return None if missing or not pattern.startswith("/") else pattern


def tilde(text):
    return text.replace(HOME, "~")


def describe(records):
    """Map each JSON key path to its types and the labels seen there."""
    shape = {}

    def visit(value, path):
        types, labels = shape.setdefault(path, (set(), set()))
        types.add(type(value).__name__.replace("NoneType", "null"))
        if isinstance(value, dict):
            # Dictionaries keyed by paths or ids are maps: hide their keys.
            is_map = len(value) > 40 or any(
                not KEY.fullmatch(k) or ID_LIKE.fullmatch(k) for k in value
            )
            for key, child in value.items():
                child_path = f"{path}.{'<key>' if is_map else key}".lstrip(".")
                visit(child, child_path)
                if (
                    isinstance(child, str)
                    and LABEL.fullmatch(child)
                    and len(shape[child_path][1]) < 30
                    and (key in LABEL_KEYS or (key == "name" and value.get("type") in TOOL_CALLS))
                ):
                    shape[child_path][1].add(child)
        elif isinstance(value, list):
            for child in value:
                visit(child, path + "[]")

    for record in records:
        visit(record, "")
    return shape


def print_shape(shape, indent="    "):
    for path, (types, labels) in sorted(shape.items()):
        if path:
            shown = f"  {{{', '.join(sorted(labels))}}}" if labels else ""
            print(f"{indent}{path}: {'|'.join(sorted(types))}{shown}")


def read_records(path, limit=3000):
    """Up to `limit` JSON values from a .json or .jsonl file."""
    records = []
    with open(path, "rb") as f:
        if path.endswith(".json"):
            data = json.loads(f.read(MAX_BYTES))
            return data if isinstance(data, list) else [data]
        for line in f.read(MAX_BYTES).splitlines()[:limit]:
            try:
                records.append(json.loads(line))
            except ValueError:
                pass
    return records


def probe_sqlite(path):
    db = sqlite3.connect(f"file:{quote(path)}?mode=ro", uri=True, timeout=5)
    tables = db.execute("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
    for (table,) in tables.fetchall():
        if table.startswith("sqlite_"):
            continue
        try:
            columns = db.execute(f'PRAGMA table_info("{table}")').fetchall()
            count = db.execute(f'SELECT count(*) FROM "{table}"').fetchone()[0]
            print(f"  table {table} ({count} rows): " + ", ".join(f"{c[1]} {c[2]}" for c in columns))
            for column in (c[1] for c in columns):
                probe_column(db, table, column)
        except sqlite3.Error as e:  # e.g. a virtual table needing an extension
            print(f"  table {table}: could not read ({type(e).__name__})")


def probe_column(db, table, column):
    """Shape of the JSON stored in one column, from its most recent rows."""
    query = f'SELECT "{column}" FROM "{table}"'
    try:
        rows = db.execute(query + " ORDER BY rowid DESC LIMIT 200").fetchall()
    except sqlite3.OperationalError:  # WITHOUT ROWID
        rows = db.execute(query + " LIMIT 200").fetchall()
    values = []
    for (cell,) in rows:
        if isinstance(cell, str) and cell[:1] in "{[":
            try:
                values.append(json.loads(cell))
            except ValueError:
                pass
    if values:
        print(f"    JSON in {table}.{column}:")
        print_shape(describe(values), indent="      ")


def probe_file(path):
    if path.endswith((".db", ".sqlite")):
        probe_sqlite(path)
        return
    if path.endswith(".zst"):
        print("    (zstd-compressed; skipped)")
        return
    records = read_records(path)
    print(f"    {len(records)} records")
    print_shape(describe(records))


def newest_first(paths):
    return sorted(paths, key=os.path.getmtime, reverse=True)


def probe_tool(tool):
    print(f"\n## {tool['name']} ({tool['id']}, {tool['format']})")
    files = set()
    for raw in tool["sessions"]:
        pattern = expand(raw)
        if pattern is None:
            continue
        found = [
            p
            for p in glob.glob(pattern, include_hidden=True)
            if not any(Path(p).match(x) for x in tool.get("exclude", []))
        ]
        if found:
            size = sum(os.path.getsize(p) for p in found) / 1e6
            newest = time.strftime("%Y-%m-%d", time.localtime(os.path.getmtime(newest_first(found)[0])))
            print(f"  {tilde(raw)}: {len(found)} file(s), {size:.1f} MB, newest {newest}")
            files.update(found)
    for raw in tool.get("detect", []):
        for folder in glob.glob(expand(raw) or "", include_hidden=True):
            if os.path.isdir(folder):
                entries = os.listdir(folder)
                names = sorted(n for n in entries if KEY.fullmatch(n.split(".")[0] or "x"))
                listed = f": {', '.join(names[:30])}" if names else ""
                print(f"  folder {tilde(raw)} has {len(entries)} entries{listed}")
    if not files:
        print("  no session files found")
        return
    samples = newest_first(files)[:2]
    for i, path in enumerate(samples, 1):
        print(f"  sample {i} ({os.path.getsize(path) / 1e6:.2f} MB, {Path(path).suffix})")
        try:
            probe_file(path)
        except Exception as e:  # one unreadable file must not stop the report
            print(f"    could not read: {type(e).__name__}")
    # Sidecar files next to the newest session (metadata, state).
    parent = os.path.dirname(samples[0])
    for sidecar in newest_first(glob.glob(os.path.join(glob.escape(parent), "*.json")))[:3]:
        if sidecar not in files:
            suffix = ".".join(Path(sidecar).name.split(".")[-2:]) if ".meta." in sidecar else Path(sidecar).name
            print(f"  sidecar {suffix if len(suffix) < 40 else '<id>.json'}")
            try:
                probe_file(sidecar)
            except Exception as e:
                print(f"    could not read: {type(e).__name__}")


def other_agents(known):
    """Folder names that look like another agent's session store."""
    hints = {"sessions", "chats", "conversations", "threads", "tasks"}
    skip = {".cache", ".cargo", ".rustup", ".npm", ".local", ".config", ".vscode", ".mozilla"}
    roots = [p for p in Path(HOME).glob(".*") if p.name not in skip]
    roots += list(Path(HOME, ".config").glob("*")) + list(Path(HOME, ".local/share").glob("*"))
    print("\n## Other folders that may belong to an agent")
    for root in sorted(roots):
        if not root.is_dir() or any(k.startswith(str(root) + "/") for k in known):
            continue
        depths = ("*", "*/*", "*/*/*")
        found = sorted({p.name for d in depths for p in root.glob(d) if p.name in hints and p.is_dir()})
        if found:
            print(f"  {tilde(str(root))} ({', '.join(found)})")


def main():
    registry = tomllib.loads(REGISTRY.read_text())
    print("memoryd probe: structure only, no message text or file contents")
    known = []
    for tool in registry["tool"]:
        known += [p for raw in tool["sessions"] if (p := expand(raw))]
        probe_tool(tool)
    other_agents(known)


if __name__ == "__main__":
    main()
