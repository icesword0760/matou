#!/usr/bin/python3 -I
"""Only the disposable adapter child. The supervisor owns the gate and CLI."""
import json
import os
from pathlib import Path
import sys
import threading

root = Path(__file__).resolve().parent
job = Path.cwd().parent / "relay"
if job.parent.parent != root or not (root / "verified").is_file():
    sys.exit(2)
job.mkdir()
for name in ("in", "out"):
    os.mkfifo(job / name, 0o600)
(job / "ready").touch()


def copy_lines(source, destination):
    for line in source:
        destination.write(line)
        destination.flush()


with (job / "in").open("wb") as dst, (job / "out").open("rb") as src:
    # Pass the launch arguments in memory only, before the protocol stream.
    header = [sys.argv[1:], os.environ["MATOU_FIXTURE_LOG"]]
    dst.write(json.dumps(header).encode() + b"\n")
    dst.flush()
    threading.Thread(
        target=copy_lines, args=(src, sys.stdout.buffer), daemon=True
    ).start()
    try:
        copy_lines(sys.stdin.buffer, dst)
    finally:
        # Signal EOF to the gate before closing the reader held by the reply thread.
        dst.close()
