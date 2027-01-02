# SPDX-License-Identifier: AGPL-3.0-only
"""Exercise the installed core, RIYA and mock provider without live credentials."""

import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile


def exercise(binaries: Path, root: Path) -> None:
    model = "deepseek-flash-latest"
    key = secrets.token_hex(24)
    key_file = root / "mock-key"
    key_file.write_text(key)
    key_file.chmod(0o600)
    busy = {
        "refuse": {
            "status": 503,
            "headers": {"Retry-After": "0"},
            "body": json.dumps({"error": {"code": "gateway_unavailable", "usage": {"completion_tokens": 2}}}),
        }
    }
    ok = {
        "parts": {
            "model": model,
            "parts": [{"text": "Recovered"}],
            "usage": {"prompt_tokens": 12, "prompt_cache_hit_tokens": 3, "completion_tokens": 4},
        }
    }
    script = root / "replies.json"
    # Four failures exhaust the core's three retries. The next run first finishes the
    # interrupted turn and then answers its own message.
    script.write_text(json.dumps([busy] * 4 + [ok] * 2))
    work = root / "work"
    work.mkdir()
    env = {"PATH": os.defpath, "HOME": str(root), "PSYCHE_HOME": str(root / "home")}
    with subprocess.Popen(
        [binaries / "psyche-mock-gateway", script], env=env, stdout=subprocess.PIPE, text=True
    ) as mock:
        try:
            url = mock.stdout.readline().strip().split()[-1]
            assert url.startswith("http://127.0.0.1:")
            env.update(
                PSYCHE_GATEWAY="RIYA", PSYCHE_FORMAT="openai-responses", RIYA_ACCOUNT="research",
                ICARUS_BASE_URL=url, ICARUS_API_KEY=f"RIYA_FILE:{key_file}", PSYCHE_ENGINES="none",
            )

            def core(*args: str) -> subprocess.CompletedProcess:
                result = subprocess.run(
                    [binaries / "psyche", *args], cwd=work, env=env,
                    capture_output=True, text=True, timeout=30, check=False,
                )
                assert key not in result.stdout + result.stderr
                return result

            command = ("run", "--model", model, "--effort", "high", "--session", "route")
            failed = core(*command, "Test the route.")
            assert failed.returncode != 0 and "Recovered" not in failed.stdout
            recovered = core(*command, "Try again.")
            assert recovered.returncode == 0 and "Recovered" in recovered.stdout
            cache = core("cache", "--session", "route", "--jsonl")
            assert cache.returncode == 0
            rows = [json.loads(line) for line in cache.stdout.splitlines()]
            assert [r["output"] for r in rows] == [2, 2, 2, 2, 4, 4]
            assert all(r["model"] == model and r["account"] == "research" for r in rows)
            assert all((r["plain"], r["read"]) == (9, 3) for r in rows[4:])
            assert all(key.encode() not in path.read_bytes() for path in root.rglob("*") if path.is_file() and path != key_file)
        finally:
            mock.terminate()
    print("RIYA stopped after four failed attempts, recovered on request and journaled six receipts.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        exercise(Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug").resolve(), Path(folder))
