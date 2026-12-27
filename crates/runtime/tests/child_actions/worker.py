#!/usr/bin/python3 -ISB
# SPDX-License-Identifier: MIT
"""Untrusted test executable. Its only inputs are a line and an empty directory."""
import json
import os
import sys
import time

line = sys.stdin.readline()
request = json.loads(line)
params = request
task = request["id"]
mode = params["task"]
assert set(params) == {"id", "task", "outputs"}
assert not set(os.environ) - {"LC_CTYPE"}
assert params["outputs"] == ["result.txt"]
assert "private" not in line and "secret" not in line
assert not os.listdir(".")
for path in ["/proc/self/environ", "/etc/passwd", "../../parent"]:
    try:
        open(path).close()
    except OSError:
        continue
    raise AssertionError(path)


def emit(event):
    print(json.dumps(event), flush=True)


if mode == "wait":
    child = os.fork()
    if not child:
        time.sleep(60)
        os._exit(1)
    with open("pids", "w") as f:
        print(os.getpid(), child, file=f)

emit({"id": task, "percent": 17})
if mode in ("crash", "repeat"):
    with open("partial", "w") as f:
        f.write("started")
    os._exit(7)
if mode == "prose":
    print("done")
    sys.exit(0)
if mode == "wrong":
    task = "different"
text = "secret-password in config" if mode == "masked" else "review"
if mode != "missing":
    with open("result.txt", "w") as f:
        f.write("broken" if mode == "changed" else text)
emit({"id": task, "artifacts": [{"path": "result.txt", "text": text}]})
if mode == "wait":
    time.sleep(60)
