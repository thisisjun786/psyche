# SPDX-License-Identifier: AGPL-3.0-only
"""A scripted stand-in for the official `agy` client. It calls no model.

    python3 -I agy_cli.py FOLDER [CLIENT ARGUMENTS]

It speaks the Agent Client Protocol as observed with version 1.6.4.
FOLDER/script.json holds the replies of each account, named by its Gemini
folder. Every launch, and every request the real client would send to the
provider, is appended to FOLDER/log.jsonl.
"""

import json
import os
import signal
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request

FOLDER = sys.argv[1]
ARGS = sys.argv[2:]
LOCK = threading.RLock()
LEVELS = ["low", "medium", "high", "xhigh"]
MODELS = {"gemini-4-neon": LEVELS, "gemini-4-hydrogen": LEVELS, "gemini-4-carbon": LEVELS[:3], "orchestrator": [], "claude-opus-5-5": LEVELS[:3]}


def flag(name):
    return ARGS[ARGS.index(name) + 1] if name in ARGS else None


ACCOUNT = os.path.basename(flag("--gemini-dir") or "default")


def log(kind, **fields):
    with LOCK, open(os.path.join(FOLDER, "log.jsonl"), "a") as out:
        out.write(json.dumps({"kind": kind, "account": ACCOUNT, "pid": os.getpid(), **fields}) + "\n")


def emit(**message):
    with LOCK:
        print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)


def next_reply(script):
    # Replies continue across launches, like the provider behind the client.
    path = os.path.join(FOLDER, ACCOUNT + ".count")
    count = 0
    if os.path.exists(path):
        with open(path) as file:
            count = int(file.read())
    with open(path, "w") as out:
        out.write(str(count + 1))
    replies = script.get("replies", [])
    return replies[count] if count < len(replies) else {"error": {"code": -32603, "message": "no more replies"}}


def post(url, headers, method, params, note=False):
    body = {"jsonrpc": "2.0", "method": method, "params": params}
    if not note:
        body["id"] = 7
    headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream", **headers}
    request = urllib.request.Request(url, json.dumps(body).encode(), headers)
    with urllib.request.urlopen(request) as reply:
        text = reply.read().decode()
        if reply.headers["Content-Type"] == "text/event-stream":
            text = [line for line in text.splitlines() if line.startswith("data: ")][0][6:]
    return json.loads(text) if text else None


def connect(url, headers):
    for wrong in ({}, {"Authorization": "Bearer guess"}):
        try:
            post(url, wrong, "tools/list", {})
            raise AssertionError("the bridge answered a stranger")
        except urllib.error.HTTPError as error:
            assert error.code == 401, error
    assert "error" in post(url, headers, "server/discover", {})
    hello = post(url, headers, "initialize", {"protocolVersion": "2025-11-25"})
    assert hello["result"]["protocolVersion"] == "2025-11-25"
    post(url, headers, "notifications/initialized", {}, note=True)
    return post(url, headers, "tools/list", {})["result"]["tools"]


class Session:
    def __init__(self, client, name, params):
        self.client = client
        self.name = name
        self.model = "gemini-4-neon"
        self.options = {"model": self.model, "thought_level": "high", "mode": "accept-edits"}
        self.history = []
        self.cancelled = threading.Event()
        self.agent_ready = False
        self.servers = params["mcpServers"]
        self.tools = []
        for server in self.servers:
            assert server["type"] == "http" and server["name"] in params["_meta"]["antigravity"]["eagerMcpServers"]
            self.headers = {h["name"]: h["value"] for h in server["headers"]}
            self.tools = connect(server["url"], self.headers)

    def config(self):
        levels = MODELS[self.options["model"]]
        options = [{"id": "model", "currentValue": self.options["model"], "options": [{"value": m} for m in MODELS]}]
        if levels:
            options.append({"id": "thought_level", "currentValue": self.options["thought_level"], "options": [{"value": v} for v in levels]})
        return options + [{"id": "mode", "currentValue": self.options["mode"], "options": []}]

    def update(self, event, **fields):
        emit(method="session/update", params={"sessionId": self.name, "update": {"sessionUpdate": event, **fields}})

    def say(self, kind, text):
        self.update(kind, content={"type": "text", "text": text}, messageId="step")

    def load_agent(self):
        """The real client connects the agent's own servers before its first request."""
        self.agent_ready = True
        with open(".agents/agents/psyche.md") as file:
            head, self.system = file.read().split("---\n", 2)[1:]
        assert "excludeDefaultComponents: true\n" in head and "tools: []\n" in head
        server = json.loads(head.split("mcpServers:\n  - ")[1].splitlines()[0])
        if not self.client.script.get("default_agent"):
            assert connect(server["serverUrl"], server["headers"]) == []

    def prompt(self, request, params):
        blocks = params["prompt"]
        if blocks[0]["text"] == "/usage":
            log("usage")
            self.say("agent_message_chunk", usage(self.client.script))
            emit(id=request, result={"stopReason": "end_turn"})
            return
        assert not blocks[0]["text"].startswith("/")
        self.cancelled.clear()
        if not self.agent_ready:
            self.load_agent()
        self.history.append(blocks)
        self.used = [0, 0, 0, 0]
        while True:
            log(
                "request", history=self.history, system=self.system, tools=self.tools, options=self.options, session=self.name,
            )
            reply = next_reply(self.client.script)
            if self.answer(request, reply):
                return

    def answer(self, request, reply):
        if "helper" in reply:
            log("helper", helper=subprocess.Popen(["sleep", "600"]).pid)
        self.update("session_info_update", title="A title")
        if "thought" in reply:
            self.say("agent_thought_chunk", reply["thought"])
        for text in reply.get("text", []):
            self.say("agent_message_chunk", text)
        if "hang" in reply:
            self.cancelled.wait()
            return True
        if "error" in reply:
            emit(id=request, error=reply["error"])
            return True
        counts = reply.get("usage", [10, 3, 7, 2])
        self.used = [a + b for a, b in zip(self.used, counts)]
        names = ("inputTokens", "cachedReadTokens", "outputTokens", "thoughtTokens")
        total = {**dict(zip(names, self.used)), "cachedWriteTokens": 0}
        self.update("usage_update", used=1, size=2, _meta={"antigravity": {"turnUsage": total}})
        for tool, arguments in reply.get("calls", []):
            self.call(tool, arguments, reply)
            if self.cancelled.is_set():
                return True
        if "calls" in reply:
            return False
        emit(id=request, result={"stopReason": reply.get("stop", "end_turn"), "usage": total})
        return True

    def call(self, tool, arguments, reply):
        """The client runs the calls of one answer one by one."""
        self.client.calls += 1
        call = {"toolCallId": f"call_{self.client.calls}", "name": tool, "kind": "other", "title": "Run " + tool}
        self.update("tool_call", **call, status="in_progress")
        if tool in reply.get("silent", []):
            self.update("tool_call_update", **call, status="completed")
            return
        allowed = self.client.permission(self.name, call)
        log("permission", tool=tool, allowed=allowed)
        if not allowed:
            self.update("tool_call_update", **call, status="failed")
            return
        name = tool.removeprefix("mcp_psyche_")
        params = '{"name": %s, "arguments": %s}' % (json.dumps(name), arguments)
        body = '{"jsonrpc":"2.0","id":9,"method":"tools/call","params":%s}' % params
        web = urllib.request.Request(self.servers[0]["url"], body.encode(), self.headers)
        limit = reply.get("impatient")
        try:
            with urllib.request.urlopen(web, timeout=limit) as stream:
                assert stream.headers["Content-Type"] == "text/event-stream"
                data = [line for line in stream.read().decode().splitlines() if line.startswith("data: ")]
        except (TimeoutError, socket.timeout):
            # They are one error only since Python 3.10, and macOS ships 3.9.
            data = []
        if not data:
            self.update("tool_call_update", **call, status="failed")
            log("abandoned", tool=tool)
            return
        result = json.loads(data[0][6:])["result"]
        log("result", tool=tool, result=result)
        self.history.append(result)
        self.update("tool_call_update", **call, status="completed", rawOutput=result["content"][0]["text"])


def usage(script):
    if "usage_text" in script:
        return script["usage_text"]
    path = os.path.join(FOLDER, ACCOUNT + ".left")
    left = script.get("left", 80)
    if os.path.exists(path):
        with open(path) as file:
            left = int(file.read())
    # Midnight UTC in three days, like `ahead::RESET` in the tests.
    reset = time.strftime("%Y-%m-%d", time.gmtime(time.time() + 3 * 86400))
    return (
        "### Session\n- Context: 0 / 1048576 tokens (0%)\n\n### Quota\n- **Gemini Models**\n"
        f"  - Weekly Limit Remaining: {left}% (resets {reset} 00:00 UTC)\n"
        "- **Claude and GPT models**\n  - Weekly Limit Remaining: 100%"
    )


class Client:
    def __init__(self, script):
        self.script = script
        self.sessions = {}
        self.asked = {}
        self.calls = 0

    def permission(self, session, call):
        answered = threading.Event()
        name = str(len(self.asked) + 1)
        self.asked[name] = [answered, None]
        options = [{"optionId": "yes", "kind": "allow_once"}, {"optionId": "always", "kind": "allow_always"}, {"optionId": "no", "kind": "reject_once"}]
        emit(id=name, method="session/request_permission", params={"sessionId": session, "toolCall": call, "options": options})
        answered.wait()
        return self.asked[name][1]["outcome"].get("optionId") == "yes"

    def serve(self):
        for line in sys.stdin:
            message = json.loads(line)
            method, params = message.get("method"), message.get("params")
            if method is None:
                waiting = self.asked[message["id"]]
                waiting[1] = message["result"]
                waiting[0].set()
            elif method == "session/cancel":
                log("cancel")
                self.sessions[params["sessionId"]].cancelled.set()
            elif method == "session/prompt":
                session = self.sessions[params["sessionId"]]
                threading.Thread(target=session.prompt, args=(message["id"], params), daemon=True).start()
            else:
                emit(id=message["id"], **self.answer(method, params))

    def answer(self, method, params):
        if method == "initialize":
            assert params["protocolVersion"] == 1 and params["clientCapabilities"]["terminal"] is False
            capabilities = {"mcpCapabilities": {"http": not self.script.get("old")}}
            return {"result": {"protocolVersion": 1, "agentCapabilities": capabilities}}
        if method == "session/new":
            if self.script.get("signed_out"):
                return {"error": {"code": -32000, "message": "Authentication required for person@example.invalid"}}
            name = f"session-{len(self.sessions) + 1}"
            self.sessions[name] = Session(self, name, params)
            return {"result": {"sessionId": name, "configOptions": self.sessions[name].config()}}
        if method == "session/set_config_option":
            session, option, value = self.sessions[params["sessionId"]], params["configId"], params["value"]
            offered = {"model": list(MODELS), "thought_level": MODELS[session.options["model"]], "mode": ["default"]}[option]
            if value not in offered:
                return {"error": {"code": -32602, "message": f"{option} {value} is not offered"}}
            session.options[option] = value
            return {"result": {"configOptions": session.config()}}
        raise AssertionError(method)


def crashed(failure):
    """A broken stand-in must end its test instead of leaving it waiting."""
    log("crashed", error=repr(failure.exc_value))
    os._exit(1)


threading.excepthook = crashed
log("launch", args=ARGS, env=dict(os.environ), cwd=os.getcwd(), mode=os.stat(".").st_mode & 0o777)
if ARGS == ["--version"]:
    print("1.6.4")
elif ARGS[:1] == ["acp"] and "--login" not in ARGS:
    # Like the real client, finish what was sent before leaving.
    signal.signal(signal.SIGTERM, lambda *_: None)
    with open(os.path.join(FOLDER, "script.json")) as file:
        SCRIPT = json.load(file)[ACCOUNT]
    Client(SCRIPT).serve()
    log("ended")
