#!/usr/bin/python3 -ISB
# SPDX-License-Identifier: MIT
"""A threaded JSON-RPC report worker with a single session/prompt turn."""
import json
import os
import sys
import threading

request = json.load(sys.stdin)
assert request["method"] == "session/prompt" and request["jsonrpc"] == "2.0"
assert set(request["params"]) == {"task", "outputs"}
assert not set(os.environ) - {"LC_CTYPE"}
assert not os.listdir(".")
task = request["id"]
source = request["params"]["task"]
assert source == "quality report"


def report():
    print(json.dumps({"jsonrpc": "2.0", "method": "session/update",
                      "params": {"id": task, "percent": 17}}), flush=True)
    text = f"{len(source.split())} words"
    path, = request["params"]["outputs"]
    with open(path, "w") as out:
        out.write(text)
    print(json.dumps({"jsonrpc": "2.0", "id": task,
                      "result": {"artifacts": [{"path": path, "text": text}]}}))


thread = threading.Thread(target=report)
thread.start()
thread.join()
