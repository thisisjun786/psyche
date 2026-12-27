#!/usr/bin/python3 -ISB
# SPDX-License-Identifier: MIT
"""Untrusted test executable. Its only inputs are a line and an empty directory."""
import json
import os
import sys
import time

line = sys.stdin.readline()
request = json.loads(line)
rpc = "jsonrpc" in request
params = request["params"] if rpc else request
task = request["id"]
mode = params["task"]
assert set(params) == ({"task", "outputs"} if rpc else {"id", "task", "outputs"})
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

if rpc:
    assert request["method"] == "session/prompt"
    emit({"jsonrpc": "2.0", "method": "session/update",
          "params": {"id": task, "percent": 17}})
else:
    emit({"id": task, "percent": 17})
if mode == "crash":
    os._exit(7)
if mode == "prose":
    print("done")
    sys.exit(0)
if mode == "wrong":
    task = "different"
if mode == "link":
    os.symlink("/etc/passwd", "result.txt")
elif mode != "missing":
    with open("result.txt", "w") as f:
        f.write("different" if mode == "changed" else "review")
artifacts = [{"path": "result.txt", "text": "review"}]
if rpc:
    emit({"jsonrpc": "2.0", "id": task, "result": {"artifacts": artifacts}})
else:
    emit({"id": task, "artifacts": artifacts})
if mode == "wait":
    time.sleep(60)
