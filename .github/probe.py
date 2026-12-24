#!/usr/bin/env python3
"""Temporary CI probe: run a command, re-emit failure lines as one annotation."""
import subprocess
import sys


def esc(text):
    return text.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")


def main():
    proc = subprocess.run(sys.argv[1:], capture_output=True, text=True)
    lines = (proc.stdout + proc.stderr).splitlines()
    keywords = (
        "FAILED",
        "panicked",
        "assertion",
        "left:",
        "right:",
        "failures:",
        "test result:",
        "error[",
        "error:",
        "thread '",
    )
    chosen = []
    mark_next = 0
    for line in lines:
        if mark_next > 0:
            chosen.append(line)
            mark_next -= 1
        elif any(k in line for k in keywords):
            chosen.append(line)
            mark_next = 6
        elif line.strip() == "failures:":
            chosen.append(line)
            mark_next = 20
    if not chosen:
        chosen = lines[-40:]
    body = "\n".join(chosen[:200])
    if len(body) > 7000:
        body = body[-7000:]
    print(f"::error::probe exit {proc.returncode} ({len(lines)} lines, {len(chosen)} shown):")
    print(f"::error::{esc(body)}")
    return proc.returncode


if __name__ == "__main__":
    sys.exit(main())
