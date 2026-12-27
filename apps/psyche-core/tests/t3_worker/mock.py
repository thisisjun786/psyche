#!/usr/bin/python3 -ISB
# SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
"""A single-turn T3 review process with no access to the parent."""
import json
import os
import sys
import time

request = json.load(sys.stdin)
launch = request["id"]
task = request["params"]["task"]
assert request == {
    "jsonrpc": "2.0",
    "id": launch,
    "method": "session/prompt",
    "params": {"task": task, "outputs": ["review.md"]},
}
assert task in {"review", "missing", "wrong", "changed", "extra", "wait", "masked"}
assert not set(os.environ) - {"LC_CTYPE"}
assert not os.listdir(".")
for path in ("../../../project/private", "/proc/self/environ"):
    try:
        open(path).close()
    except OSError:
        continue
    raise AssertionError(path)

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
if task != "missing":
    with open("review.md", "w") as output:
        output.write("different" if task == "changed" else text)
files = [{"path": "review.md", "text": text}]
if task == "extra":
    files.append({"path": "patch.diff", "text": "out of scope"})
print(json.dumps({"jsonrpc": "2.0", "id": "another" if task == "wrong" else launch,
                  "result": {"artifacts": files}}), flush=True)
if task == "wait":
    time.sleep(60)
