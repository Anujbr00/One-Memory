import json
import re
import subprocess
import sys


def esc(text):
    return text.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")


def emit(name, text):
    for i in range(0, max(len(text), 1), 850):
        chunk = text[i : i + 850]
        print(f"::error::{esc(f'{name} chunk {i // 850}: ' + chunk)}")
        if i // 850 > 45:
            break


if len(sys.argv) > 1 and sys.argv[1] == "clippy":
    result = subprocess.run(
        ["cargo", "clippy", "--locked", "--all-targets", "--message-format=json"],
        capture_output=True,
        text=True,
    )
    for line in result.stdout.splitlines():
        try:
            message = json.loads(line)
        except ValueError:
            continue
        if message.get("reason") != "compiler-message":
            continue
        diag = message.get("message", {})
        if diag.get("level") not in ("error", "warning"):
            continue
        text = diag.get("message", "")
        for child in diag.get("children", []):
            text += "\n" + child.get("message", "")
        spans = diag.get("spans", [])
        if spans:
            span = spans[0]
            fname = span.get("file_name", "")
            short = fname[fname.rfind("/src/") + 1:] if "/src/" in fname else fname
            if "/tests/" in fname:
                short = "tests/" + fname.rsplit("/tests/", 1)[1]
            text = f"{short}:{span.get('line_start', 1)} " + text
        emit("CLIPPY", text)
    sys.exit(result.returncode)

result = subprocess.run(
    ["cargo", "test", "--locked"],
    capture_output=True,
    text=True,
)
out = result.stdout + "\n" + result.stderr
sections = re.split(r"(?m)^---- (.+?) stdout ----$", out)
for i in range(1, len(sections) - 1, 2):
    name, body = sections[i], sections[i + 1]
    body = body.split("\n---- ")[0]
    emit(f"TESTFAIL {name}", body)
for line in out.splitlines():
    if "test result:" in line:
        emit("summary", line)
    if line.startswith("error") and ("error[" in line or "error:" in line):
        emit("compile", line)
sys.exit(result.returncode)
