# SPDX-License-Identifier: MIT
"""Exercise the installed Core and worker against a local Responses endpoint."""

import hashlib
import json
import queue
import shutil
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

PRIVATE = "Enjoys caf\u00e9 tea."
WORDS = ["I love tea for its aroma.", "I enjoy tea because it is warm."]


def exercise(binary, home, *, product=False):
    work = home / "work"
    (work / "sub").mkdir(parents=True)
    requests = []
    actions = []
    private = []
    invalid_reply = False

    class Endpoint(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            data = json.dumps(body)
            label = body.get("text", {}).get("format", {}).get("name")
            if label == "moirai_answer":
                private.append(body)
                text = {"choice": 1}
                if invalid_reply:
                    text = {"aside": "Enjoys cafe\u0301 tea!"}
            elif label == "form_draw":
                text = {
                    "claims": [
                        {
                            "line": 1,
                            "quote": w,
                            "text": w,
                            "holder": "local",
                            "kind": "fact",
                            "origin": None,
                            "about": None,
                            "relation": None,
                            "from": None,
                            "through": None,
                            "always": None,
                        }
                        for w in WORDS
                        if w in data
                    ][:1]
                }
            elif label == "moirai_deduce" and "taste" not in data:
                text = {"observations": []}
            elif label == "moirai_deduce":
                text = {
                    "observations": [
                        {"kind": "taste", "topic": "tea", "text": "Enjoys tea."}
                    ]
                }
            elif label == "moirai_induce":
                text = {"patterns": [{"text": PRIVATE, "confidence": "medium"}]}
            elif label:
                text = {}
            else:
                requests.append(body)
                text = actions.pop(0)
            if isinstance(text, tuple):
                name, args = text
                item = {
                    "type": "function_call",
                    "call_id": name,
                    "name": name,
                    "arguments": json.dumps(args),
                }
            else:
                if isinstance(text, dict):
                    text = json.dumps(text)
                item = {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": text}],
                }
            event = {
                "type": "response.completed",
                "response": {
                    "output": [item],
                    "usage": {"input_tokens": 20, "output_tokens": 20},
                },
            }
            reply = f"data: {json.dumps(event)}\n\n".encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(reply)))
            self.end_headers()
            self.wfile.write(reply)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Endpoint)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    if product:
        folder = home / "product"
        (folder / "agents").mkdir(parents=True)
        (folder / "product.yaml").write_text(
            "format: unstable-1\nname: Harbor\nmade_for: 0.1.0-alpha.2\nfeatures: []\n"
        )
        (folder / "agents/core.yaml").write_text("name: Mara\n")
    policy = {
        "answers": {
            name: [
                hashlib.sha256(q.encode()).hexdigest()
                for q in (
                    "Tea?",
                    "What is two plus two?",
                    "Delegate the tea file.",
                    "Return only tea inventory JSON.",
                )
            ]
            for name in ("chat", "work")
        },
        "reactions": ["I like the aroma, too.", "Thank you for asking."],
        "owner": ["Harbor" if product else "psyche", "local", "core"],
        "sessions": {"past0": True, "past1": True},
        "experiences": [
            {
                "session": f"past{i}",
                "seq": 3,
                "revision": 1,
                "id": i,
                "start": 0,
                "end": len(w),
                "target": "person",
            }
            for i, w in enumerate(WORDS)
        ],
    }

    def environment(feelings, mind):
        env = dict(
            PSYCHE_HOME=str(home),
            PSYCHE_FORMAT="openai-responses",
            ICARUS_BASE_URL=f"http://127.0.0.1:{server.server_port}/v1",
            ICARUS_API_KEY="fixture-only",
            PSYCHE_MIND="on" if mind else "off",
            PSYCHE_ENGINES="moirai",
            PSYCHE_PEER_POLICY=json.dumps(policy),
            PSYCHE_PEER_FEELINGS="on" if feelings else "off",
        )
        if product:
            env["PSYCHE_PRODUCT"] = str(folder)
        return env

    def run(
        session,
        prompt,
        *replies,
        allow="delegate",
        feelings=False,
        prepare=False,
        mind=True,
    ):
        actions.extend(replies)
        args = [
            binary,
            "run",
            "--session",
            session,
            "--model",
            "fixture",
            "--jsonl",
            "--engines",
            "moirai",
            "--allow",
            allow,
        ]
        if prepare:
            args.append("--wait-engines")
        result = subprocess.run(
            [*args, prompt],
            env=environment(feelings, mind),
            cwd=work,
            capture_output=True,
            check=False,
            text=True,
            timeout=12,
        )
        assert result.returncode == 0 and not actions, (result, actions)
        assert PRIVATE not in result.stdout + result.stderr
        return [json.loads(line) for line in result.stdout.splitlines()]

    def recalled_location(quote):
        for item in requests[-1]["input"]:
            if item.get("role") != "user":
                continue
            for part in item["content"]:
                try:
                    note = json.loads(part["text"])
                except (KeyError, json.JSONDecodeError):
                    continue
                if not isinstance(note, dict) or note.get("kind") != "moirai":
                    continue
                for fact, (record, _) in zip(note["facts"], note["ids"], strict=True):
                    if fact["quote"] == quote:
                        location = {k: fact[k] for k in ("message", "start", "end")}
                        return dict(location, record=record)
        raise AssertionError("missing editable short fact")

    # Start with an explicit saved fact, then switch the host to Mind.
    run(
        "past0",
        WORDS[0],
        ("remember", {"quote": WORDS[0]}),
        "OK",
        allow="remember",
        mind=False,
    )
    assert any(i.get("output") == "saved" for i in requests[-1]["input"])
    run("before", "What do I love?", "OK")
    old = recalled_location(WORDS[0])
    # The standing fact adds an opening note before the second observation.
    policy["experiences"][1]["seq"] = 4
    run("past1", WORDS[1], "Understood.", prepare=True, feelings=True)
    run("prepare", "Understood.", "OK.", prepare=True, feelings=True)
    run("chat", "Tea?", "A cup?", prepare=True)
    assert not private
    events = run("chat", "Tea?", "A cup?", feelings=True)
    if product:
        assert not private and events[-1]["answer"] == "A cup?"
        server.shutdown()
        server.server_close()
        return
    assert len(private) == 1 and PRIVATE in json.dumps(private, ensure_ascii=False)
    assert not private[0].get("tools")
    assert events[-1]["answer"] == "A cup?"
    assert (
        "".join(e["text"] for e in events if e["type"] == "text")
        == "A cup? I like the aroma, too."
    )
    result = run("chat", "Return only tea inventory JSON.", '{"tea":3}', feelings=True)
    assert result[-1]["answer"] == '{"tea":3}'
    assert len(private) == 1
    for prompt, answer in [
        ("Return tea inventory as CSV only.", "item,count\ntea,3"),
        ("Return only the uppercase label for tea.", "TEA"),
    ]:
        events = run("chat", prompt, answer, feelings=True)
        assert "".join(e["text"] for e in events if e["type"] == "text") == answer
    run("chat", "What is two plus two?", "Four.", feelings=True)
    assert "memory_data" in json.dumps(requests)
    run("unauthorized", "Tea?", "No aside.", feelings=True)
    shutil.copytree(home / "sessions", home / "baseline")
    for permit in [False, True]:
        outcomes = []
        for feelings in [False, True]:
            shutil.rmtree(home / "sessions")
            shutil.copytree(home / "baseline", home / "sessions")
            file = work / "sub" / "note"
            file.unlink(missing_ok=True)
            start = len(requests)
            events = run(
                "work",
                "Delegate the tea file.",
                (
                    "delegate",
                    {
                        "name": "helper",
                        "folder": "sub",
                        "task": "Handle the file",
                        "tools": ["write"],
                    },
                ),
                ("write", {"path": "note", "content": "identical work"}),
                "child finished",
                "parent finished",
                allow="delegate,write" if permit else "delegate",
                feelings=feelings,
            )
            questions = [
                (e["tool"], e["arguments"]) for e in events if e["type"] == "permission"
            ]
            assert questions and questions[0][0] == "delegate"
            assert len(requests) - start == 4
            assert "Handle the file" in json.dumps(requests[start + 1])
            assert file.exists() == permit
            if permit:
                assert file.read_bytes() == b"identical work"
            outcomes.append(
                (questions, file.read_bytes() if permit else None, events[-1]["answer"])
            )
        assert outcomes[0] == outcomes[1]
    assert len(private) == 1
    # Keep Core open while memory extraction and the private choice compete
    # for the same model slot. The public response remains unchanged.
    with subprocess.Popen(
        [binary, "rpc", "--session", "chat", "--model", "fixture"],
        cwd=work,
        env=environment(True, True),
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    ) as rpc:
        messages = queue.Queue()

        def receive():
            for line in rpc.stdout:
                messages.put(json.loads(line))

        threading.Thread(target=receive, daemon=True).start()
        try:
            for turn in [1, 2]:
                actions.append("A cup?")
                print(
                    json.dumps({"type": "prompt", "id": turn, "text": "Tea?"}),
                    file=rpc.stdin,
                    flush=True,
                )
                display = ""
                while True:
                    event = messages.get(timeout=15)
                    assert PRIVATE not in json.dumps(event, ensure_ascii=False)
                    if event["type"] == "text":
                        display += event["text"]
                    if event["type"] == "done":
                        assert event["answer"] == "A cup?"
                        assert display == "A cup? I like the aroma, too.", display
                        break
        finally:
            rpc.terminate()
    assert len(private) == 3
    # Never render model-supplied prose, even when the only visible
    # change to an impression is a different Unicode representation.
    invalid_reply = True
    events = run("chat", "Tea?", "A cup?", feelings=True)
    assert "".join(e["text"] for e in events if e["type"] == "text") == "A cup?"
    invalid_reply = False
    assert len(private) > 3
    before_correction = len(private)
    new = "I never loved tea. I meant coffee."
    run(
        "correct",
        "Correction: " + new,
        ("correct", {"quote": new, "old": old}),
        "OK",
        allow="correct",
        prepare=True,
        feelings=True,
    )
    assert any(i.get("output") == "saved" for i in requests[-1]["input"])
    run("chat", "Tea?", "Just coffee.", feelings=True)
    run("after", "What do I love?", "OK", feelings=True)
    assert recalled_location(new)["record"] != old["record"]
    assert WORDS[0] not in json.dumps(requests[-1]["input"])
    assert WORDS[1] in json.dumps(requests[-1]["input"])
    saved = "I grow purple orchids."
    run("save", saved, ("remember", {"quote": saved}), "OK", allow="remember")
    assert any(i.get("output") == "saved" for i in requests[-1]["input"])
    run("orchid", "What do I grow?", "OK")
    assert recalled_location(saved)["record"] > old["record"]
    assert json.dumps(requests[-1]["input"]).count(saved) == 2  # quote and text
    assert len(private) == before_correction
    assert PRIVATE not in json.dumps(requests, ensure_ascii=False)
    assert "I like the aroma, too." not in json.dumps(requests)
    server.shutdown()
    server.server_close()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as root:
        exercise(Path(sys.argv[1]).resolve(), Path(root))
    with tempfile.TemporaryDirectory() as root:
        exercise(Path(sys.argv[1]).resolve(), Path(root), product=True)
    print("Parent answers, child writes, permissions and isolation passed.")
