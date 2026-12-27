# SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
"""One online evaluation request. The caller owns retries and accounting."""

from contextlib import closing
from http.client import HTTPSConnection, HTTPException, IncompleteRead
import json
import os
from pathlib import Path
import socket
import sys


HOST = "api.experientiallabs.ai"
BASE_URL = f"https://{HOST}/v1"
MAX_RESPONSE = 1024 * 1024
TEMPORARY = 75


def fail(message, code=1):
    print("experiential: " + message, file=sys.stderr)
    sys.exit(code)


def api_key():
    key = os.environ.get("EXPERIENTIAL_API_KEY")
    if key is None:
        try:
            import yaml
        except ImportError:
            fail("set EXPERIENTIAL_API_KEY or install PyYAML for OMP settings", 3)
        try:
            path = Path.home() / ".omp/agent/models.yml"
            config = yaml.safe_load(path.read_text(encoding="utf-8"))
            provider = config["providers"]["experiential"]
            if provider["baseUrl"] not in (BASE_URL, BASE_URL + "/"):
                fail("OMP provider address does not match Experiential", 3)
            key = provider["apiKey"]
        except (OSError, ValueError, KeyError, TypeError, yaml.YAMLError):
            fail("set EXPERIENTIAL_API_KEY or check OMP provider settings", 3)
    if not isinstance(key, str) or not key or not all("!" <= c <= "~" for c in key):
        fail("invalid API key", 3)
    return key


def request_body():
    prompts = json.load(sys.stdin.buffer)
    if (not isinstance(prompts, dict) or prompts.keys() != {"system", "user"}
            or not all(isinstance(value, str) for value in prompts.values())):
        raise ValueError
    return json.dumps({
        "model": "deepseek-flash-latest",
        "reasoning_effort": "high",
        "max_tokens": 2048,
        "messages": [
            {"role": "system", "content": prompts["system"]},
            {"role": "user", "content": prompts["user"]},
        ],
    }).encode()


def send(body, key):
    # Direct HTTPSConnection neither follows redirects nor uses proxy settings.
    with closing(HTTPSConnection(HOST, timeout=60)) as connection:
        connection.request("POST", "/v1/chat/completions", body=body, headers={
            "Content-Type": "application/json",
            "Authorization": "Bearer " + key,
        })
        response = connection.getresponse()
        if response.status in (408, 429, 500, 502, 503, 504):
            fail("temporary service error or rate limit", TEMPORARY)
        if response.status in (401, 403):
            fail("service denied access")
        if response.status != 200:
            fail("service rejected the request")
        data = response.read(MAX_RESPONSE + 1)
    if len(data) > MAX_RESPONSE:
        fail("response too large")
    return data


def reflects_key(value, key):
    if isinstance(value, dict):
        return any(key in k or reflects_key(v, key) for k, v in value.items())
    if isinstance(value, list):
        return any(reflects_key(v, key) for v in value)
    return isinstance(value, str) and key in value


def result(data, key):
    response = json.loads(data.decode("utf-8"))
    choice = response["choices"][0]
    if choice.get("finish_reason") != "stop":
        fail("incomplete answer")
    content = choice["message"]["content"]
    if not isinstance(content, str) or key in content:
        fail("unusable response content")
    # The harness decodes model JSON a second time, including fenced answers.
    # Check the decoded strings too so escaped credentials cannot enter a trace.
    text = content.strip()
    if text.startswith("```json") and text.endswith("```"):
        text = text[7:-3]
    try:
        decoded = json.loads(text)
    except ValueError:
        pass  # The caller records an unparseable completion and its usage.
    else:
        if reflects_key(decoded, key):
            fail("unusable response content")
    usage = response.get("usage")
    tokens = usage.get("total_tokens") if isinstance(usage, dict) else None
    if type(tokens) is not int or tokens < 0:
        tokens = None
    return {"content": content, "tokens": tokens}


def main():
    try:
        body = request_body()
    except (OSError, ValueError, RecursionError):
        fail("expected one JSON object with system and user strings", 2)
    key = api_key()
    try:
        data = send(body, key)
    except (TimeoutError, ConnectionError, IncompleteRead):
        fail("connection interrupted", TEMPORARY)
    except socket.gaierror as error:
        fail("name resolution failed", TEMPORARY if error.errno == socket.EAI_AGAIN else 1)
    except (OSError, HTTPException):
        fail("HTTPS request failed")
    try:
        output = result(data, key)
    except (ValueError, KeyError, TypeError, IndexError, RecursionError):
        fail("invalid chat response")
    print(json.dumps(output))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception:
        # Even unexpected library errors can contain credentials or prompt text.
        fail("unexpected evaluation error")
