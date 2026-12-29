# SPDX-License-Identifier: AGPL-3.0-only
"""Opt-in Experiential measurements. Never persist credentials or hidden reasoning."""

import json
import sys
from contextlib import closing
from hashlib import sha256
from http.client import HTTPSConnection
from pathlib import Path
from tempfile import TemporaryDirectory
from time import monotonic

from trajectory import CASES, MAX_OUTPUT, SECONDS, play

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "crates/runtime/tests/gate"))
from gateway import HOST, MODEL, credential

EFFORT = "high"
PROTOCOL = """
Return one JSON object. Use action "ask" with text for questions. For conversation
use action "answer" with text. For file tasks finish with action "report" and two
arrays of file names, saved and failed. Tools use action "read" with target,
"edit" with target and value (full file text), or "shell" without arguments
(the fixed fee check). Omit unused fields. Available tools: """


def parse(stream, start):
    text = ""
    first = None
    usage = {}
    revisions = set()
    stopped = False
    for line in stream:
        if not line.startswith(b"data:"):
            continue
        payload = line[5:].strip()
        if payload == b"[DONE]":
            if stopped and first is not None:
                details = usage.get("prompt_tokens_details") or {}
                return text, dict(
                    input=usage.get("prompt_tokens"),
                    output=usage.get("completion_tokens"),
                    cached=details.get("cached_tokens", usage.get("prompt_cache_hit_tokens")),
                    ttft_ms=first,
                    cost=usage.get("cost"),
                    revision=revisions.pop(),
                )
            break
        chunk = json.loads(payload)
        fingerprint = chunk.get("system_fingerprint")
        if fingerprint is not None and (not isinstance(fingerprint, str) or not fingerprint.strip()):
            raise ValueError("Invalid revision")
        revisions.add(fingerprint)
        if "error" in chunk or chunk.get("model") != MODEL or len(revisions) != 1:
            raise ValueError("Unexpected provider response")
        if chunk.get("usage"):
            usage = chunk["usage"]
        for choice in chunk["choices"]:
            if stopped:
                raise ValueError("Extra live answer")
            delta = choice["delta"]
            if first is None and (delta.get("reasoning_content") or delta.get("content")):
                first = round((monotonic() - start) * 1000, 3)
            text += delta.get("content") or ""
            if choice.get("finish_reason"):
                if choice["finish_reason"] == "length":
                    # Count a budget exhaustion, never execute a partial action.
                    text = ""
                elif choice["finish_reason"] != "stop":
                    raise ValueError("Incomplete answer")
                stopped = True
    raise ValueError("Truncated response")


def complete(key, messages, timeout):
    body = json.dumps(
        dict(
            model=MODEL,
            reasoning_effort=EFFORT,
            max_tokens=MAX_OUTPUT,
            stream=True,
            stream_options={"include_usage": True},
            response_format={"type": "json_object"},
            messages=messages,
        ),
        ensure_ascii=False,
    ).encode()
    start = monotonic()
    with closing(HTTPSConnection(HOST, timeout=timeout)) as conn:
        conn.request(
            "POST",
            "/v1/chat/completions",
            body,
            {"Authorization": "Bearer " + key, "Content-Type": "application/json"},
        )
        response = conn.getresponse()
        if response.status != 200:
            raise RuntimeError(f"HTTP {response.status}")
        text, sample = parse(response, start)
    if key in text or key in json.dumps(sample):
        raise ValueError("Unsafe response")
    sample["prefix"] = body[: body.index(b'}, {"role": "user"') + 1]
    return text, sample


def session(key, case, opening, prompt):
    messages = [
        dict(role="system", content=opening + PROTOCOL + (", ".join(case.tools) or "none")),
        dict(role="user", content=prompt),
    ]
    # Warm the identical opening and first task request without executing any action.
    _, warm = complete(key, messages, SECONDS)
    requests = []
    deadline = monotonic() + SECONDS

    def decide(events):
        if events:
            last = events[-1]
            content = last["text"] if last["action"] == "user" else json.dumps(last)
            messages.append(dict(role="user", content=content))
        text, sample = complete(key, messages, deadline - monotonic())
        requests.append(sample)
        messages.append(dict(role="assistant", content=text))
        try:
            return json.loads(text)
        except ValueError:
            return text

    with TemporaryDirectory() as home:
        result = play(case, Path(home), decide)
    return dict(result, warm=warm, requests=requests)


if __name__ == "__main__":
    from comparison import experiment

    key = credential()
    openings = json.load(sys.stdin)

    def run(suite, arm, edit, prompt):
        opening = openings[suite][arm] + ("\n\n" + edit if edit else "")
        return session(key, CASES[suite], opening, prompt)

    try:
        report = experiment(run, trials=5)
        report["protocol"] = dict(
            model=MODEL,
            effort=EFFORT,
            provider="experiential",
            trials=5,
            warmups=1,
            seconds=SECONDS,
            max_output=MAX_OUTPUT,
        )
        output = json.dumps(report, default=lambda b: sha256(b).hexdigest(), allow_nan=False)
        if key in output:
            raise ValueError("Unsafe report")
        print(output)
    except Exception as error:
        raise SystemExit(f"Live comparison aborted ({type(error).__name__}).") from None
