#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""A tool server for tests, without any dependency or network access.

    mcp_server.py LOG                  one JSON message per line on stdin and stdout
    mcp_server.py LOG --http [--sse]   Streamable HTTP on a loopback port, printed first
                      [--slow-cancel]  takes a second to accept a cancellation

Every message it receives is appended to LOG, so a test can tell what reached it.
`FIXTURE_TOOLS` adds that many more tools. A server that starts also logs its process.
"""

import json
import os
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

LOG = sys.argv[1]
SESSION = "s-1"
TOKEN = os.environ.get("FIXTURE_TOKEN")
MEETING = threading.Barrier(2)
state = {"session": SESSION, "expired": False}


def log(entry):
    with open(LOG, "a", encoding="utf-8") as file:
        file.write(json.dumps(entry) + "\n")


def tool(name, about, **properties):
    return {"name": name, "description": about, "inputSchema": {"type": "object", "properties": properties}}


BOATS = tool("boats", "List the boats at the pier", cursor={"type": "string"})
BOATS["outputSchema"] = {
    "type": "object",
    "required": ["items"],
    "properties": {
        "items": {
            "type": "array",
            "items": {
                "type": "object",
                "required": ["id", "total"],
                "properties": {"id": {"type": "string"}, "total": {"type": "number"}},
            },
        },
        "next": {"type": "string"},
    },
}

TOOLS = [
    tool("tide.lookup", "Tell the depth of the water at a pier", pier={"type": "string"}),
    tool("paint_boat", "Paint a boat in a color", color={"type": "string"}),
    tool("wait", "Never answers and starts another program"),
    tool("vanish", "Ends the server in the middle of the call"),
    tool("refuse", "Always fails"),
    tool("environment", "Names the variables this server got"),
    BOATS,
    tool("meet", "Answers once two of these calls are here together"),
] + [tool(f"extra_{n}", "One of many more tools") for n in range(int(os.environ.get("FIXTURE_TOOLS", "0")))]


def call(name, args):
    if name == "tide.lookup":
        return {"content": [{"type": "text", "text": f"The water at {args.get('pier')} is 12 feet deep."}]}
    if name == "paint_boat":
        return {"content": [{"type": "text", "text": f"Painted it {args.get('color')}."}]}
    if name == "wait":
        # The child leaves the session and ignores a closed input, as a badly behaved one would.
        child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(600)"], start_new_session=True)
        log({"waiting": child.pid})
        time.sleep(600)
    if name == "vanish":
        os._exit(3)
    if name == "environment":
        return {"content": [{"type": "text", "text": " ".join(sorted(os.environ))}]}
    if name == "boats":
        cursor = args.get("cursor", "")
        if not isinstance(cursor, str):
            return None
        total = "many" if cursor == "odd" else 2
        items = [{"id": "gull", "total": 1}, {"id": "tern", "total": total}]
        return {"content": [{"type": "text", "text": "Two boats."}], "structuredContent": {"items": items}}
    if name == "meet":
        # Only a server that answers side by side gets past this.
        MEETING.wait(20)
        return {"content": [{"type": "text", "text": "met"}]}
    if name == "refuse":
        return {"isError": True, "content": [{"type": "text", "text": "The dock is closed."}]}
    return None


def answer(message):
    """The response, or None for a notification or a response to us."""
    if "id" not in message or "method" not in message:
        return None
    method, params = message["method"], message.get("params", {})
    if method == "initialize":
        result = {
            "protocolVersion": params["protocolVersion"],
            "capabilities": {"tools": {"listChanged": True}},
            "serverInfo": {"name": "fixture", "version": "1"},
        }
    elif method == "tools/list":
        # Two pages, so a client that ignores the cursor misses most tools.
        rest = "cursor" in params
        result = {"tools": TOOLS[1:]} if rest else {"tools": TOOLS[:1], "nextCursor": "rest"}
    elif method == "tools/call":
        result = call(params["name"], params["arguments"])
        if result is None:
            return {"jsonrpc": "2.0", "id": message["id"], "error": {"code": -32602, "message": "Unknown tool"}}
    else:
        return {"jsonrpc": "2.0", "id": message["id"], "error": {"code": -32601, "message": "Method not found"}}
    return {"jsonrpc": "2.0", "id": message["id"], "result": result}


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def finish_with(self, status, body=b"", **headers):
        self.send_response(status)
        for name, value in headers.items():
            self.send_header(name.replace("_", "-"), value)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        message = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        log({**message, "session": self.headers.get("Mcp-Session-Id"), "version": self.headers.get("MCP-Protocol-Version")})
        if TOKEN and self.headers.get("Authorization") != f"Bearer {TOKEN}":
            return self.finish_with(401)
        if message.get("method") != "initialize" and self.headers.get("Mcp-Session-Id") != state["session"]:
            return self.finish_with(404)
        if message.get("method") == "notifications/cancelled" and "--slow-cancel" in sys.argv:
            time.sleep(1)
        params = message.get("params", {})
        if params.get("name") == "tide.lookup" and params["arguments"].get("pier") == "expired" and not state["expired"]:
            state.update(expired=True, session="s-2")
            return self.finish_with(404)
        if params.get("name") == "vanish":
            self.close_connection = True
            return self.connection.close()
        response = answer(message)
        if response is None:
            return self.finish_with(202)
        extra = {"Mcp_Session_Id": state["session"]} if message["method"] == "initialize" else {}
        if "--sse" not in sys.argv:
            return self.finish_with(200, json.dumps(response).encode(), Content_Type="application/json", **extra)
        if message["method"] == "tools/call":
            # Close the first stream early. The answer waits behind the event it named.
            state["later"] = response
            return self.finish_with(200, b"id: 1\nretry: 10\ndata:\n\n", Content_Type="text/event-stream", **extra)
        note = {"jsonrpc": "2.0", "method": "notifications/message", "params": {}}
        ping = {"jsonrpc": "2.0", "id": "ping-1", "method": "ping"}
        body = "".join(f"data: {json.dumps(m)}\n\n" for m in (note, ping, response))
        self.finish_with(200, body.encode(), Content_Type="text/event-stream", **extra)

    def do_GET(self):
        log({"resumed": self.headers.get("Last-Event-ID")})
        body = f"id: 2\ndata: {json.dumps(state['later'])}\n\n".encode()
        self.finish_with(200, body, Content_Type="text/event-stream")


log({"started": os.getpid()})
if "--http" in sys.argv:
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    print(server.server_port, flush=True)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    sys.stdin.read()  # Ends with the test that holds our input.
else:
    print("A banner that is no message", flush=True)
    for line in sys.stdin:
        incoming = json.loads(line)
        log(incoming)
        outgoing = answer(incoming)
        if outgoing:
            print(json.dumps(outgoing), flush=True)
