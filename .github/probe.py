import json
import subprocess
import sys


def esc(text):
    return text.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")


def emit(title, text, props=""):
    for i in range(0, max(len(text), 1), 850):
        chunk = text[i : i + 850]
        print(f"::error{props} title={title} ({i // 850}):{esc(chunk)}")
        if i > 850 * 45:
            break


result = subprocess.run(
    ["cargo", "clippy", "--locked", "--all-targets", "--message-format=json", "--", "-D", "warnings"],
    capture_output=True,
    text=True,
)
count = 0
for line in result.stdout.splitlines():
    try:
        obj = json.loads(line)
    except ValueError:
        continue
    if obj.get("reason") != "compiler-message":
        continue
    message = obj.get("message", {})
    if message.get("level") not in ("error", "warning"):
        continue
    spans = message.get("spans") or []
    props = ""
    if spans:
        span = spans[0]
        props = f" file={span.get('file_name', '')},line={span.get('line_start', 1)},col={span.get('column_start', 1)}"
    emit(f"CLIPPY {message.get('level')}", message.get("rendered") or message.get("message", ""), props)
    count += 1
if count == 0 and result.returncode != 0:
    tail = (result.stderr or result.stdout)[-6000:]
    emit("CARGO-ERROR", tail)
print(f"probe diagnostics: {count}, exit {result.returncode}")
sys.exit(result.returncode)
