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


result = subprocess.run(
    ["cargo", "test", "--locked"],
    capture_output=True,
    text=True,
)
out = result.stdout + "\n" + result.stderr
sections = re.split(r"(?m)^---- (.+?) stdout ----$", out)
emitted = 0
for i in range(1, len(sections) - 1, 2):
    name, body = sections[i], sections[i + 1]
    body = body.split("\n---- ")[0]
    loc = re.search(r"panicked at ([^:\s]+):(\d+):(\d+)", body)
    props = ""
    if loc:
        props = f"file={loc.group(1)},line={loc.group(2)}"
    emit(name, body, props)
    emitted += 1
for line in out.splitlines():
    if "test result:" in line:
        emit("summary", line)
sys.exit(result.returncode)
