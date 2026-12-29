# SPDX-License-Identifier: AGPL-3.0-only
"""A scripted stand-in for the official `codex` client. It calls no model.

    python3 -I codex_cli.py FOLDER [CLIENT ARGUMENTS]

It speaks the app-server JSON-RPC protocol as observed with version 0.180.0.
FOLDER/script.json holds the replies of each account, named by the folder that
holds the linked sign-in. Every launch, and every request the real client would
send to the provider, is appended to FOLDER/log.jsonl.
"""

import json
import os
import subprocess
import sys
import time

FOLDER = sys.argv[1]
ARGS = sys.argv[2:]
HOME = os.environ.get("CODEX_HOME", "")
LOGIN = os.path.realpath(os.path.join(HOME, "auth.json"))
ACCOUNT = os.path.basename(os.path.dirname(LOGIN))
THREAD = "thread-1"


def log(kind, **fields):
    line = json.dumps({"kind": kind, "account": ACCOUNT, "pid": os.getpid(), **fields})
    with open(os.path.join(FOLDER, "log.jsonl"), "a") as out:
        out.write(line + "\n")


def emit(**message):
    print(json.dumps(message), flush=True)


def notify(method, **params):
    emit(method=method, params={"threadId": THREAD, **params}, emittedAtMs=1)


def text(path):
    with open(path) as file:
        return file.read()


def next_reply(script):
    # Replies continue across launches, like the provider behind the client.
    path = os.path.join(FOLDER, ACCOUNT + ".count")
    count = int(text(path)) if os.path.exists(path) else 0
    with open(path, "w") as out:
        out.write(str(count + 1))
    replies = script["replies"]
    return replies[count] if count < len(replies) else {"error": "serverOverloaded"}


class Client:
    def __init__(self, script):
        self.script = script
        self.history = []
        self.waiting = {}
        self.turns = 0
        self.requests = 0
        self.thread = {}

    def read(self):
        line = sys.stdin.readline()
        if not line:
            sys.exit(0)
        return json.loads(line)

    def serve(self):
        while True:
            message = self.read()
            method, params = message.get("method"), message.get("params")
            if method is None:
                self.result(message)
            elif method == "initialized":
                notify("remoteControl/status/changed", threadId=None, status="disabled")
            elif method == "turn/start":
                self.start_turn(message["id"], params)
            else:
                emit(id=message["id"], **self.answer(method, params))

    def answer(self, method, params):
        script = self.script
        if method == "initialize":
            assert params["capabilities"]["experimentalApi"] is True
            return {"result": {"codexHome": HOME}}
        if method == "account/read":
            kind = script.get("auth", "chatgpt")
            account = {"type": kind, "email": "person@example.invalid", "planType": script.get("plan", "plus")}
            return {"result": {"account": account if kind else None, "requiresOpenaiAuth": True}}
        if method == "account/rateLimits/read":
            log("limits")
            if "limits_error" in script:
                return {"error": {"code": -32603, "message": script["limits_error"]}}
            limits = script.get("limits", window(10))
            return {"result": {"rateLimits": limits, **script.get("limits_extra", {})}}
        if method == "thread/start":
            self.thread = params
            model = script.get("model", params["model"])
            return {"result": {"thread": {"id": THREAD}, "model": model, "modelProvider": "openai"}}
        if method == "thread/inject_items":
            for item in params["items"]:
                assert "type" in item, item
                self.history.append(item)
                notify("rawResponseItem/completed", turnId="auto-compact-0", item=item)
            return {"result": {}}
        raise AssertionError(method)

    def start_turn(self, request, params):
        assert params["input"] == [] and not self.waiting
        self.turns += 1
        self.turn = f"turn-{self.turns}"
        self.options = {k: v for k, v in params.items() if k in ("effort", "outputSchema")}
        emit(id=request, result={"turn": {"id": self.turn, "status": "inProgress"}})
        notify("turn/started", turn={"id": self.turn})
        self.sample()

    def result(self, message):
        call = self.waiting.pop(message["id"])
        output = message["result"]["contentItems"][0]["text"]
        item = {"type": "function_call_output", "call_id": call, "output": output}
        self.history.append(item)
        notify("rawResponseItem/completed", turnId=self.turn, item=item)
        if not self.waiting:
            self.sample()

    def raw(self, item):
        note = {"internal_chat_message_metadata_passthrough": {"turn_id": self.turn}}
        self.history.append(item)
        notify("rawResponseItem/completed", turnId=self.turn, item={**item, **note})

    def fail(self, info, retry=False):
        error = {"message": "account person@example.invalid: buy more at https://example.invalid", "codexErrorInfo": info}
        notify("error", turnId=self.turn, error=error, willRetry=retry)
        if not retry:
            notify("turn/completed", turn={"id": self.turn, "status": "failed", "error": error})

    def sample(self):
        """One request to the provider."""
        log("request", history=self.history, thread=self.thread, options=self.options)
        reply = next_reply(self.script)
        if "limits" in reply:
            emit(method="account/rateLimits/updated", params={"rateLimits": reply["limits"]})
        for _ in range(reply.get("retries", 0)):
            self.fail({"responseStreamDisconnected": {"httpStatusCode": None}}, retry=True)
        if "helper" in reply:
            helper = subprocess.Popen(["sleep", "600"])
            log("helper", helper=helper.pid)
        if "send" in reply:
            emit(**json.loads(json.dumps(reply["send"]).replace("$TURN", self.turn)))
        self.requests += 1
        said = reply.get("text")
        if said is not None:
            notify("item/started", turnId=self.turn, item={"type": "agentMessage"})
            notify("item/agentMessage/delta", turnId=self.turn, itemId="m", delta=said)
        if reply.get("retry_late"):
            self.fail({"responseStreamDisconnected": {"httpStatusCode": None}}, retry=True)
        if "hang" in reply:
            time.sleep(600)
        if "error" in reply:
            self.fail(reply["error"])
            return
        self.raw({"type": "reasoning", "id": f"rs_{self.requests}", "summary": [], "content": None, "encrypted_content": "E"})
        if said is not None:
            content = [{"type": "output_text", "text": said, "annotations": []}]
            self.raw({"type": "message", "id": f"msg_{self.requests}", "role": "assistant", "status": "completed", "content": content})
        calls = reply.get("calls", [])
        for call, tool, arguments in calls:
            self.raw({"type": "function_call", "id": "fc_" + call, "call_id": call, "name": tool, "arguments": arguments})
        usage = {"inputTokens": 18, "cachedInputTokens": 3, "cacheWriteInputTokens": 5, "outputTokens": 7}
        usage.update(reply.get("usage", {}))
        notify("rawResponse/completed", turnId=self.turn, responseId="r", usage=usage)
        # The client runs parallel calls at once, so requests come in any order.
        for index, (call, tool, arguments) in reversed(list(enumerate(calls))):
            notify("item/started", turnId=self.turn, item={"type": "dynamicToolCall"})
            self.waiting[index] = call
            fields = {"callId": call, "tool": tool, "namespace": None, "arguments": json.loads(arguments)}
            emit(method="item/tool/call", id=index, params={"threadId": THREAD, "turnId": self.turn, **fields})
        if not calls:
            notify("turn/completed", turn={"id": self.turn, "status": "completed", "error": None})


def window(percent):
    return {"limitId": "codex", "primary": {"usedPercent": percent, "windowDurationMins": 300, "resetsAt": 4102444800}}


log("launch", args=ARGS, env=dict(os.environ), cwd=os.getcwd(), mode=os.stat(".").st_mode & 0o777)
if ARGS[:2] == ["debug", "models"]:
    entry = {
        "slug": "gpt-6.2-sol",
        "tool_mode": "code_mode_only",
        "apply_patch_tool_type": "freeform",
        "default_service_tier": "priority",
        "multi_agent_version": "v2",
        "context_window": 272000,
        "model_messages": {"multi_agent": "x", "kept": "y"},
    }
    print(json.dumps({"models": [entry]}))
elif ARGS == ["app-server"]:
    with open(os.path.join(FOLDER, "script.json")) as file:
        SCRIPT = json.load(file)["accounts"][ACCOUNT]
    names = ("config.toml", "models.json")
    linked = os.path.islink(os.path.join(HOME, "auth.json"))
    log("home", linked=linked, login=LOGIN, files={name: text(os.path.join(HOME, name)) for name in names})
    Client(SCRIPT).serve()
