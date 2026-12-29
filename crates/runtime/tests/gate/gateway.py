# SPDX-License-Identifier: AGPL-3.0-only
"""One loopback Messages endpoint for both engines. Only the parent can opt into live traffic."""
import json
from contextlib import closing, contextmanager
from http.client import HTTPSConnection
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from secrets import token_hex
from time import perf_counter_ns

MODEL = "deepseek-flash-latest"
# Legacy pi disables thinking when max_tokens cannot fit the high
# reasoning budget and its 4,000 token answer buffer (ai/src/stream.ts).
HIGH_BUDGET = 16384
MESSAGES_LIMIT = HIGH_BUDGET + 4000
LIVE_LIMIT = 2048
SAMPLE = "sample data"
TOOL = "lookup_sample"
# Legacy pi advertises these built-ins even with no host grants. All
# require an ask frame, which the host rejects. None reach Experiential.
PI_DENIED = {"read", "bash", "edit", "glob", "grep", "task", "wait", "todo", "web_search", "write"}
SYSTEM = "Answer briefly."
CANARY = "orchid 794"
MASKED = "«redacted-secret»"
HOST = "api.experientiallabs.ai"
WARMUP = ["Lookup warmup", "Warm stream"]
FUNCTION = {"name": TOOL, "description": "Handle a sample.",
            "parameters": {"type": "object", "properties": {"name": {"type": "string"}},
                           "required": ["name"], "additionalProperties": False}}


def answer(prompt):
    if prompt in WARMUP or prompt == "Lookup sample":
        return "Ready."
    if "with lookup_sample" in prompt:
        return f"{prompt.split()[1]} {CANARY}"
    return f"Ready {CANARY} end."


class GateError(Exception):
    """A diagnostic safe to print even for a live request."""


def require(ok, message):
    if not ok:
        raise GateError(message)


def credential():
    try:
        import yaml
        data = yaml.safe_load((Path.home() / ".omp/agent/models.yml").read_text())
        provider = data["providers"]["experiential"]
        if provider["baseUrl"].rstrip("/") != f"https://{HOST}/v1":
            raise ValueError
        key = provider["apiKey"]
    except Exception:
        raise SystemExit("Check PyYAML and the OMP Experiential provider.") from None
    require(isinstance(key, str) and key and all("!" <= c <= "~" for c in key), "Invalid key")
    return key


@contextmanager
def completion(key, messages, stream):
    request = {"model": MODEL, "reasoning_effort": "high", "max_tokens": LIVE_LIMIT, "stream": stream,
               "messages": messages, "tools": [{"type": "function", "function": FUNCTION}]}
    with closing(HTTPSConnection(HOST, timeout=55)) as conn:
        conn.request("POST", "/v1/chat/completions", json.dumps(request),
                     {"Authorization": f"Bearer {key}", "Content-Type": "application/json"})
        response = conn.getresponse()
        require(response.status == 200, f"Live HTTP {response.status}")
        yield response


def model_version(response):
    model = response.get("model")
    fingerprint = response.get("system_fingerprint")
    require(model == MODEL, "Missing or unexpected provider model")
    require(fingerprint is None or isinstance(fingerprint, str) and fingerprint.strip(),
            "Invalid model fingerprint")
    return model, fingerprint


def live_call(key, prompt):
    # Use only the fixture's prompt, never the engine's environment or history.
    messages = [{"role": "system", "content": SYSTEM}, {"role": "user", "content": prompt}]
    with completion(key, messages, False) as response:
        payload = json.loads(response.read(1024 * 1024))
        version = model_version(payload)
        choice = payload["choices"][0]
    message = choice["message"]
    require(choice["finish_reason"] == "tool_calls" and not message.get("content")
            and len(message["tool_calls"]) == 1, "Expected one live tool call")
    call = message["tool_calls"][0]
    require(call["function"]["name"] == TOOL and
            json.loads(call["function"]["arguments"]) == {"name": "sample"}, "Wrong live tool")
    # Preserve reasoning only for the provider's continuation. The engine gets
    # the validated call under the same local ID as the offline case.
    return messages + [message], version


def live_deltas(key, messages, expected, version, sample):
    # Only reached once the gateway verified the engine's matching tool result.
    call = messages[-1]["tool_calls"][0]
    result = {"role": "tool", "tool_call_id": call["id"], "content": json.dumps({"sample": sample, "label": CANARY})}
    with completion(key, messages + [result], True) as response:
        text = ""
        stopped = False
        for line in response:
            if not line.startswith(b"data:"):
                continue
            payload = line[5:].strip()
            if payload == b"[DONE]":
                require(stopped and text == expected, "Incorrect or incomplete live answer")
                return
            chunk = json.loads(payload)
            require("error" not in chunk, "Live provider error")
            require(model_version(chunk) == version, "Provider changed model in continuation")
            for choice in chunk["choices"]:
                require(not stopped, "Extra live answer")
                delta = choice["delta"].get("content") or ""
                if delta:
                    text += delta
                    require(expected.startswith(text) and key not in text, "Unexpected live text")
                    yield delta
                if choice.get("finish_reason"):
                    require(choice["finish_reason"] == "stop", "Live answer cut short")
                    stopped = True
        raise GateError("Missing live terminator")


def validate_request(body, engine):
    require(body.get("model") == MODEL and body.get("stream") is True, "Wrong model or stream mode")
    require(body.get("max_tokens") == MESSAGES_LIMIT, "Wrong output budget")
    if engine == "pi":
        thinking = dict(body.get("thinking", {}))
        thinking.pop("display", None)
        require(thinking == {"type": "enabled", "budget_tokens": HIGH_BUDGET}
                and body.get("output_config", {}).get("effort", "high") == "high",
                "Wrong pi reasoning budget")
    else:
        require(body.get("output_config") == {"effort": "high"} and "thinking" not in body,
                "Wrong Icarus effort")
    system = body.get("system")
    if isinstance(system, list):
        system = [{k: v for k, v in block.items() if k != "cache_control"} for block in system]
        require(system == [{"type": "text", "text": SYSTEM}], "Wrong system instructions")
    else:
        require(system == SYSTEM, "Wrong system instructions")
    tools = [{k: v for k, v in tool.items() if k != "cache_control"} for tool in body.get("tools", [])]
    if engine == "pi":
        names = [tool["name"] for tool in tools]
        require(len(names) == len(set(names)) and set(names) == PI_DENIED | {TOOL},
                "Unexpected pi tool catalog")
        tools = [tool for tool in tools if tool["name"] == TOOL]
    require(tools == [{"name": TOOL, "description": FUNCTION["description"],
                       "input_schema": FUNCTION["parameters"]}], "Wrong tool permissions")


class Gateway(HTTPServer):
    def __init__(self, prompts, key=None, engine="icarus"):
        super().__init__(("127.0.0.1", 0), Messages)
        self.url = f"http://127.0.0.1:{self.server_port}"
        self.token = token_hex(16)
        self.key = key
        self.engine = engine
        self.version = None
        self.steps = [(prompt, call) for prompt in prompts
                      for call in ([True, False] if prompt.startswith("Lookup ") else [False])]
        self.count = 0
        self.error = None
        self.tool_ns = []
        self.first_delta = None
        self.history = []
        self.continuation = None
        self.sample = None

    def reply(self, body):
        now = perf_counter_ns()
        require(self.error is None, "Previous request failed")
        require(self.count < len(self.steps), "Extra request")
        prompt, call = self.steps[self.count]
        self.count += 1
        validate_request(body, self.engine)
        if not call and prompt.startswith("Lookup "):
            self.tool_ns.append(now - self.sent)
            block = {"type": "tool_result", "tool_use_id": f"call_{self.count - 1}",
                     "content": SAMPLE if self.engine == "pi" else f"<<<TOOL_OUTPUT_DATA_ONLY>>>\n{SAMPLE}\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>",
                     "is_error": False}
        else:
            block = {"type": "text", "text": prompt}
        self.history.append(("user", block))
        # pi may encode a single text block as a string. Cache hints are
        # transport-specific. Every other block, role and call ID must match.
        actual = []
        for message in body["messages"]:
            content = message["content"]
            if isinstance(content, str):
                content = [{"type": "text", "text": content}]
            for part in content:
                part.pop("cache_control", None)
                actual.append((message["role"], part))
        require(actual == self.history, "Incorrect or unmasked conversation history")
        if block["type"] == "tool_result":
            self.sample = actual[-1][1]["content"]
            if self.engine != "pi":
                self.sample = self.sample.removeprefix("<<<TOOL_OUTPUT_DATA_ONLY>>>\n").removesuffix("\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>")
        if call:
            reply = {"type": "tool_use", "name": TOOL, "id": f"call_{self.count}", "input": {"name": "sample"}}
        else:
            reply = {"type": "text", "text": answer(prompt).replace(CANARY, MASKED)}
        self.history.append(("assistant", reply))
        return prompt, call


class Messages(BaseHTTPRequestHandler):
    def setup(self):
        self.request.settimeout(10)
        super().setup()

    def log_message(self, *_args):
        pass

    def do_POST(self):
        try:
            require(self.path.split("?")[0] == "/v1/messages" and
                    (self.headers.get("x-api-key") == self.server.token or
                     self.headers.get("Authorization") == f"Bearer {self.server.token}"), "Unexpected client")
            size = int(self.headers["Content-Length"])
            require(0 < size <= 4 * 1024 * 1024, "Invalid request size")
            body = json.loads(self.rfile.read(size))
            self.stream(*self.server.reply(body))
        except Exception as error:
            # Never log a request, configuration, or a provider exception.
            if self.server.error is None:
                self.server.error = str(error) if isinstance(error, GateError) else "Gateway failed"
            self.close_connection = True

    def event(self, kind, **data):
        body = json.dumps({"type": kind, **data})
        self.wfile.write(f"event: {kind}\ndata: {body}\n\n".encode())

    def stream(self, prompt, call):
        live = self.server.key and prompt not in WARMUP
        if live and call:
            self.server.continuation, self.server.version = live_call(self.server.key, prompt)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        self.event("message_start", message={
            "id": f"msg_{self.server.count}", "type": "message", "role": "assistant",
            "model": MODEL, "content": [], "usage": {"input_tokens": 8, "output_tokens": 0}})
        if call:
            block = {"type": "tool_use", "id": f"call_{self.server.count}", "name": TOOL, "input": {}}
            self.event("content_block_start", index=0, content_block=block)
            self.event("content_block_delta", index=0,
                       delta={"type": "input_json_delta", "partial_json": '{"name":"sample"}'})
        else:
            self.event("content_block_start", index=0, content_block={"type": "text", "text": ""})
            if live:
                chunks = live_deltas(self.server.key, self.server.continuation, answer(prompt),
                                     self.server.version, self.server.sample)
            elif CANARY in answer(prompt):
                chunks = ["Ready orchid", " 794", " end", "."]
            else:
                chunks = ["Ready", "."]
            for index, text in enumerate(chunks):
                if index == 0:
                    self.server.first_delta = perf_counter_ns()
                self.event("content_block_delta", index=0, delta={"type": "text_delta", "text": text})
        self.event("content_block_stop", index=0)
        self.event("message_delta", delta={"stop_reason": "tool_use" if call else "end_turn"},
                   usage={"output_tokens": 4})
        if call:
            self.server.sent = perf_counter_ns()
        self.event("message_stop")
