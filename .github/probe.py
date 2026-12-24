import re
import subprocess
import sys


def esc(text):
    return text.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")


def emit(name, text, props=""):
    for i in range(0, max(len(text), 1), 850):
        chunk = text[i : i + 850]
        print(f"::error{props}::{esc(f'TESTFAIL {name} chunk {i // 850}: ' + chunk)}")
        if i // 850 > 45:
            break


import json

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
        where = ""
        if spans:
            span = spans[0]
            fname = span.get("file_name", "")
            short = fname[fname.rfind("/src/") + 1:] if "/src/" in fname else fname
            where = f"{short}:{span.get('line_start', 1)} "
        text = where + text
        for i in range(0, max(len(text), 1), 850):
            chunk = text[i : i + 850]
            print(f"::error::{esc('CLIPPY chunk ' + str(i // 850) + ': ' + chunk)}")
    tail = (result.stderr or "")[-4000:] + "\n---STDOUTTAIL---\n" + (result.stdout or "")[-4000:]
    for i in range(0, len(tail), 850):
        chunk = tail[i : i + 850]
        print(f"::error::{esc('CLIPPYRAW chunk ' + str(i // 850) + ' rc=' + str(result.returncode) + ': ' + chunk)}")
    sys.exit(result.returncode)

result = subprocess.run(
    ["cargo", "test", "--locked"],
    capture_output=True,
    text=True,
)
out = result.stdout + "\n" + result.stderr
sections = re.split(r"(?m)^---- (.+?) stdout ----$", out)
# sections: prefix, name, body, name, body, ...
emitted = 0
for i in range(1, len(sections) - 1, 2):
    name, body = sections[i], sections[i + 1]
    body = body.split("\n---- ")[0]
    loc = re.search(r"panicked at ([^:\s]+):(\d+):(\d+)", body)
    props = ""
    if loc:
        props = f" file={loc.group(1)},line={loc.group(2)},col={loc.group(3)}"
    emit(name, body.strip()[:6000], props)
    emitted += 1
for line in out.splitlines():
    if "FAILED" in line or line.startswith("failures:") or "test result:" in line:
        emit("summary", line)
print(f"probe failures emitted: {emitted}, exit {result.returncode}")
sys.exit(result.returncode)
