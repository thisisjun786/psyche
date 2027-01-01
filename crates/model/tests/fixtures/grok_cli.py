# SPDX-License-Identifier: AGPL-3.0-only
"""A scripted stand-in for the official `grok` client. It contacts nobody.

The first argument is the test's folder. `script.json` there maps an account,
named by the folder of its sign-in file, to its billing reply and answers.
"""

import json
import os
import signal
import subprocess
import sys
import time
import uuid

ROOT = sys.argv[1]
ARGS = sys.argv[2:]
ACCOUNT = os.path.basename(os.path.dirname(os.environ.get("GROK_AUTH_PATH", "")))
with open(os.path.join(ROOT, "script.json"), encoding="utf-8") as file:
    SCRIPT = json.load(file).get(ACCOUNT, {})


def log(kind, **fields):
    line = json.dumps({"kind": kind, "account": ACCOUNT, **fields}) + "\n"
    with open(os.path.join(ROOT, "log.jsonl"), "a", encoding="utf-8") as out:
        out.write(line)


def say(event):
    print(json.dumps(event), flush=True)


def agent():
    log("agent", args=ARGS, env=dict(os.environ))
    for line in sys.stdin:
        request = json.loads(line)
        reply = {"jsonrpc": "2.0", "id": request["id"]}
        say({"jsonrpc": "2.0", "method": "_x.ai/settings/update", "params": {}})
        if request["method"] == "authenticate" and SCRIPT.get("signed_out"):
            reply["error"] = {"code": -32000, "message": "Not signed in"}
        elif request["method"] == "_x.ai/billing":
            log("billing", method=request["method"])
            reply["result"] = SCRIPT.get("billing", {})
        else:
            log("request", method=request["method"], params=request["params"])
            reply["result"] = {}
        say(reply)


def hang():
    helper = subprocess.Popen(["sleep", "60"])

    def stop(*_):
        time.sleep(0.2)
        log("saved")
        sys.exit(143)

    signal.signal(signal.SIGTERM, stop)
    log("hanging", pids=[os.getpid(), helper.pid])
    while True:
        time.sleep(1)


def session():
    # The real client refuses a name that is taken or unknown.
    resumed = "--resume" in ARGS
    name = ARGS[ARGS.index("--resume" if resumed else "--session-id") + 1]
    path = os.path.join(os.environ["GROK_HOME"], uuid.UUID(name).hex)
    if os.path.exists(path) != resumed:
        say({"type": "error", "message": "Couldn't open the session"})
        sys.exit(1)
    return path


def answer():
    saved = session()
    prompt = ARGS[ARGS.index("--prompt-file") + 1]
    with open(prompt, encoding="utf-8") as file:
        blocks = json.load(file)
    with open(os.path.join(os.environ["GROK_HOME"], "config.toml"), encoding="utf-8") as file:
        config = file.read()
    log(
        "launch",
        args=ARGS,
        env=dict(os.environ),
        blocks=blocks,
        config=config,
        scratch=os.path.dirname(prompt),
        mode=os.stat(os.path.dirname(prompt)).st_mode & 0o777,
    )
    counter = os.path.join(ROOT, ACCOUNT + ".count")
    count = 0
    if os.path.exists(counter):
        with open(counter, encoding="utf-8") as file:
            count = int(file.read())
    with open(counter, "w", encoding="utf-8") as file:
        file.write(str(count + 1))
    reply = SCRIPT["replies"][count]
    if "tools" in reply or reply.get("ready", True):
        say({"type": "available_commands", "tools": reply.get("tools", []), "commands": []})
    say({"type": "thought", "data": "hidden"})
    for text in reply.get("text", []):
        say({"type": "text", "data": text})
    for event in reply.get("events", []):
        say(event)
    if reply.get("hang"):
        hang()
    if "error" in reply:
        say({"type": "error", "message": reply["error"]})
        sys.exit(1)
    if reply.get("eof"):
        return
    usage = {"input_tokens": 60, "output_tokens": 7, "cache_read_input_tokens": 40}
    end = {"type": "end", "stopReason": "end_turn", "usage": usage}
    end["modelUsage"] = {ARGS[ARGS.index("--model") + 1] + "-0709": {}}
    say({**end, **reply.get("end", {})})
    # The client saves the session only after it has answered.
    if not reply.get("unsaved"):
        time.sleep(0.1)
        with open(saved, "w", encoding="utf-8") as file:
            file.write("saved")


if ARGS[:1] == ["agent"]:
    agent()
else:
    answer()
