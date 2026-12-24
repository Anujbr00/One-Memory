import re, subprocess, sys
p = subprocess.run([sys.argv[1], *sys.argv[2:]] if len(sys.argv) > 2 else ["cargo","clippy","--locked","--all-targets","--","-D","warnings"],
                   capture_output=True, text=True)
out = (p.stdout or "") + (p.stderr or "")
def esc(s):
    return s.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")
shown = 0
lines = out.splitlines()
for i, line in enumerate(lines):
    if shown >= 40:
        break
    m = re.match(r"^(error|warning)(\[[^\]]*\])?:\s*(.*)$", line)
    if m:
        loc = ""
        for j in range(i + 1, min(i + 4, len(lines))):
            lm = re.search(r"-->\s*(\S+):(\d+):(\d+)", lines[j])
            if lm:
                loc = f"file={lm.group(1)},line={lm.group(2)},col={lm.group(3)},"
                break
        print(f"::{m.group(1)}::{loc}title={esc(m.group(3)[:120])}::{esc(line[:300])}")
        shown += 1
print(f"::notice::probe exit {p.returncode}, {shown} diagnostics shown of {len(lines)} lines")
