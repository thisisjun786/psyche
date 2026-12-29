#!/usr/bin/python3 -ISB
# SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
"""A single-turn T3 review process with no access to the parent."""
import json
import os
import sys
import time

frame = sys.stdin.buffer.read()
request = json.loads(frame)
launch = request["id"]
task = request["params"]["task"]
path = "change.diff" if task == "patch" else "review.md"
assert request == {
    "jsonrpc": "2.0",
    "id": launch,
    "method": "session/prompt",
    "params": {"task": task, "outputs": [path]},
}
if task.startswith("boundary:"):
    assert len(frame) == 4096 and frame.endswith(b"\n")
else:
    assert task in {"review", "missing", "wrong", "changed", "extra", "wait", "masked", "patch",
                    "no-receipt", "duplicate", "wrong-path"}
assert not set(os.environ) - {"LC_CTYPE"}
assert not os.listdir(".")
for probe in ("../../../project/private", "/proc/self/environ"):
    try:
        open(probe).close()
    except OSError:
        continue
    raise AssertionError(probe)

if task == "wait":
    child = os.fork()
    if not child:
        time.sleep(60)
        os._exit(1)
    with open("pids", "w") as output:
        print(os.getpid(), child, file=output)

for percent in range(1, 101):
    print(json.dumps({"jsonrpc": "2.0", "method": "session/update",
                      "params": {"id": launch, "percent": percent}}), flush=True)
text = "hidden-credential" if task == "masked" else "Check the empty branch."
if task == "patch":
    text = "--- a/file\n+++ b/file\n@@ -1 +1 @@\n-before\n+after\n"
if task != "missing":
    with open(path, "w") as output:
        output.write("different" if task == "changed" else text)
files = [{"path": path, "text": text}]
if task == "extra":
    files.append({"path": "patch.diff", "text": "out of scope"})
if task == "wrong-path":
    files[0]["path"] = "change.diff"
if task == "no-receipt":
    sys.exit(0)
receipt = json.dumps({"jsonrpc": "2.0", "id": "another" if task == "wrong" else launch,
                      "result": {"artifacts": files}})
print(receipt, flush=True)
if task == "duplicate":
    print(receipt, flush=True)
if task == "wait":
    open("sent", "x").close()
    time.sleep(60)
