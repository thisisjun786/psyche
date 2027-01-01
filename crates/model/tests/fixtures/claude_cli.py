# SPDX-License-Identifier: AGPL-3.0-only
"""A scripted stand-in for the official `claude` client. It calls no model.

    python3 -I claude_cli.py FOLDER [CLIENT ARGUMENTS]

It speaks the client's stream-json and in-process MCP protocol as observed with
version 2.1.358. FOLDER/script.json holds the replies of each account, named by
the last part of CLAUDE_CONFIG_DIR or "default". Every launch, and every request
the real client would send to the provider, is appended to FOLDER/log.jsonl.
"""

import json
import os
import subprocess
import sys
import time

FOLDER = sys.argv[1]
ARGS = sys.argv[2:]
ACCOUNT = os.path.basename(os.environ.get("CLAUDE_CONFIG_DIR", "default"))
with open(os.path.join(FOLDER, "script.json")) as script:
    WHOLE = json.load(script)
SCRIPT = WHOLE["accounts"].get(ACCOUNT)
SESSION = "00000000-0000-4000-8000-000000000000"


def log(kind, **fields):
    line = json.dumps({"kind": kind, "account": ACCOUNT, "pid": os.getpid(), **fields})
    with open(os.path.join(FOLDER, "log.jsonl"), "a") as out:
        out.write(line + "\n")


def emit(kind, **fields):
    print(json.dumps({"type": kind, "session_id": SESSION, **fields}), flush=True)


def option(name):
    return ARGS[ARGS.index(name) + 1] if name in ARGS else None


def next_reply():
    # Replies continue across launches, like the provider behind the client.
    path = os.path.join(FOLDER, ACCOUNT + ".count")
    count = int(open(path).read()) if os.path.exists(path) else 0
    with open(path, "w") as out:
        out.write(str(count + 1))
    replies = SCRIPT["replies"]
    return replies[count] if count < len(replies) else {"error": {"api_error_status": 500}}


class Client:
    def __init__(self):
        self.requests = 0
        self.queue = []
        self.messages = []
        self.tools = []

    def read(self):
        line = sys.stdin.readline()
        if not line:
            sys.exit(0)
        return json.loads(line)

    def ask(self, method, params=None):
        """Send one MCP request and return the ID to wait for."""
        self.requests += 1
        message = {"jsonrpc": "2.0", "id": self.requests, "method": method, "params": params or {}}
        emit(
            "control_request",
            request_id=f"r{self.requests}",
            request={"subtype": "mcp_message", "server_name": "psyche", "message": message},
        )
        return f"r{self.requests}"

    def wait(self, request):
        while True:
            line = self.read()
            if line["type"] == "control_response" and line["response"]["request_id"] == request:
                assert line["response"]["subtype"] == "success", line
                reply = line["response"]["response"]["mcp_response"]
                assert reply["id"] == self.requests, line
                return reply["result"]
            self.queue.append(line)

    def start(self):
        hello = self.read()
        assert hello["request"]["subtype"] == "initialize", hello
        self.wait(self.ask("initialize", {"protocolVersion": "2025-11-25"}))
        emit(
            "control_response",
            response={"subtype": "success", "request_id": hello["request_id"], "response": {}},
        )
        self.wait(self.ask("notifications/initialized"))
        self.tools = self.wait(self.ask("tools/list"))["tools"]
        resume = option("--resume")
        if resume:
            with open(resume) as rows:
                for row in map(json.loads, rows):
                    message = row["message"]
                    self.messages.append({"role": message["role"], "content": message["content"]})

    def usage(self):
        """Report the account's use. The switch that quiets the client stops it."""
        self.read()
        asked = self.read()
        assert asked["request"]["subtype"] == "get_usage", asked
        quiet = "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC" in os.environ
        limits = None if quiet else SCRIPT.get("usage")
        response = {"rate_limits_available": True, "rate_limits": limits}
        reply = {"subtype": "success", "request_id": asked["request_id"], "response": response}
        emit("control_response", response=reply)

    def init(self):
        names = ["mcp__psyche__" + tool["name"] for tool in self.tools]
        if option("--json-schema"):
            names.append("StructuredOutput")
        emit(
            "system",
            subtype="init",
            tools=names + SCRIPT.get("extra_tools", []),
            apiKeySource=SCRIPT.get("key_source", "none"),
        )

    def fail(self, error):
        emit("assistant", message={"model": "<synthetic>", "content": []}, error="unknown", parent_tool_use_id=None)
        fields = {"terminal_reason": "api_error", "result": "account person@example.invalid", **error}
        emit("result", subtype="success", is_error=True, **fields)

    def turn(self):
        self.init()
        while True:
            prompt = option("--system-prompt-file")
            log(
                "request",
                messages=self.messages,
                tools=self.tools,
                system=open(prompt).read() if prompt else option("--system-prompt"),
            )
            reply = next_reply()
            if reply.get("hang"):
                time.sleep(600)
            if reply.get("exit"):
                sys.exit(1)
            if "error" in reply:
                if "limits" in reply:
                    emit("rate_limit_event", rate_limit_info=reply["limits"])
                return self.fail(reply["error"])
            results = self.answer(reply)
            if results is None:
                return None
            self.messages.append({"role": "user", "content": results})

    def event(self, kind, **fields):
        emit("stream_event", event={"type": kind, **fields}, parent_tool_use_id=None)

    def answer(self, reply):
        usage = {"input_tokens": 10, "cache_creation_input_tokens": 5, "cache_read_input_tokens": 3, "output_tokens": 1}
        model = option("--model").removesuffix("[1m]")
        message = {"model": reply.get("model", model), "usage": usage}
        self.event("message_start", message=message)
        waiting = []
        for index, block in enumerate(reply["content"]):
            if block["type"] == "thinking":
                start = {"type": "thinking", "thinking": "", "signature": ""}
                self.event("content_block_start", index=index, content_block=start)
                delta = {"type": "signature_delta", "signature": block["signature"]}
            elif block["type"] == "text":
                self.event("content_block_start", index=index, content_block={"type": "text", "text": ""})
                delta = {"type": "text_delta", "text": block["text"]}
            else:
                empty = {**block, "input": {}}
                self.event("content_block_start", index=index, content_block=empty)
                delta = {"type": "input_json_delta", "partial_json": json.dumps(block["input"])}
            self.event("content_block_delta", index=index, delta=delta)
            self.event("content_block_stop", index=index)
            name = block.get("name", "")
            if name.startswith("mcp__psyche__") and not reply.get("skip_calls"):
                call = {
                    "name": name.removeprefix("mcp__psyche__"),
                    "arguments": block["input"],
                    "_meta": {"claudecode/toolUseId": block["id"]},
                }
                # The client opens the first call before the message ends.
                waiting.append((block["id"], call))
                if len(waiting) == 1:
                    opened = self.ask("tools/call", call)
        if reply.get("die"):
            sys.exit(1)
        self.event("message_delta", delta={"stop_reason": reply["stop"]}, usage={"output_tokens": reply.get("output", 7)})
        self.event("message_stop")
        self.messages.append({"role": "assistant", "content": reply["content"]})
        if "limits" in reply:
            emit("rate_limit_event", rate_limit_info=reply["limits"])
        if reply["stop"] != "tool_use" or option("--json-schema"):
            emit("result", subtype="success", is_error=False, terminal_reason="completed")
            return None
        if reply.get("pause"):
            time.sleep(600)
        results = []
        for index, (call_id, call) in enumerate(waiting):
            result = self.wait(opened if index == 0 else self.ask("tools/call", call))
            results.append(
                {
                    "type": "tool_result",
                    "tool_use_id": call_id,
                    "content": result["content"],
                    "is_error": result["isError"],
                }
            )
        return results


def main():
    if ARGS == ["--version"]:
        print(WHOLE.get("version", "2.1.358") + " (Claude Code)")
        return
    if option("--effort") not in (None, "low", "medium", "high", "xhigh", "max"):
        print("Warning: Unknown --effort value: person@example.invalid", file=sys.stderr, flush=True)
    log("launch", args=ARGS, env=dict(os.environ), cwd=os.getcwd(), mode=os.stat(".").st_mode & 0o777)
    if ARGS[:2] == ["auth", "status"]:
        signed_in = {"loggedIn": True, "authMethod": "claude.ai", "apiProvider": "firstParty"}
        print(json.dumps(SCRIPT.get("auth", signed_in), indent=2))
        return
    if ARGS[:2] == ["auth", "login"]:
        print("Open the sign-in page and paste the code.")
        if "CLAUDE_CONFIG_DIR" in os.environ:
            os.makedirs(os.environ["CLAUDE_CONFIG_DIR"], exist_ok=True)
            with open(os.path.join(os.environ["CLAUDE_CONFIG_DIR"], ".credentials.json"), "w") as out:
                json.dump({"claudeAiOauth": {"accessToken": "secret-marker"}}, out)
        return
    if ARGS[:2] == ["auth", "logout"]:
        os.remove(os.path.join(os.environ["CLAUDE_CONFIG_DIR"], ".credentials.json"))
        return
    if SCRIPT.get("helper"):
        # A helper of the client. It must not outlive the client either.
        helper = subprocess.Popen(["sleep", "600"], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
        log("helper", helper=helper.pid)
    client = Client()
    if "--include-partial-messages" not in ARGS:
        return client.usage()
    client.start()
    if "CLAUDE_CODE_RESUME_INTERRUPTED_TURN" in os.environ:
        client.turn()
    while True:
        line = client.queue.pop(0) if client.queue else client.read()
        assert line["type"] == "user", line
        client.messages.append(line["message"])
        client.turn()


main()
