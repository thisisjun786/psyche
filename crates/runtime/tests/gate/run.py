# SPDX-License-Identifier: AGPL-3.0-only
"""Run from the workspace root. CI exercises the same gateway without pi or a model account."""
import argparse
import json
import os
import subprocess
import sys
import tempfile
import threading
from pathlib import Path
from statistics import median
from time import perf_counter_ns

from gateway import (
    CANARY, FUNCTION, MASKED, MESSAGES_LIMIT, MODEL, SAMPLE, SYSTEM, TOOL, WARMUP,
    GateError, Gateway, answer, credential, require,
)

TURN_SECONDS = 60
WARM = 4
TURNS = 104
RSS_LIMIT_KIB = 32 * 1024
MOCK = ["Lookup sample", "Stream the answer"]


def send(child, frame):
    child.stdin.write((frame if isinstance(frame, str) else json.dumps(frame)) + "\n")
    child.stdin.flush()


def receive(child):
    for line in child.stdout:
        if line.startswith("{"):
            return json.loads(line)
    raise GateError("Engine exited before completing the turn")


def open_pi(child, gateway):
    require(receive(child)["type"] == "hello", "Missing pi hello")
    model = {"id": MODEL, "api": "anthropic-messages", "base_url": gateway.url,
             "api_key": gateway.token, "context_window": 32000, "max_output": MESSAGES_LIMIT,
             "images": False, "reasoning": True}
    tool = {**FUNCTION, "load_mode": "essential"}
    send(child, {"type": "open", "version": 1, "system_prompt": SYSTEM, "tools": [tool],
                 "models": [model], "model": MODEL, "effort": "high", "session": "gate",
                 "tool_limit": TURN_SECONDS, "mcp_servers": [], "result_max": 32000, "agents": [],
                 "subagents": {"depth": 1, "at_once": 4, "answers": 30, "turn_requests": 120}})


def turn(child, prompt, engine, gateway):
    calls = 0
    first = None
    text = ""
    visible = ""
    start = perf_counter_ns()
    send(child, {"type": "say", "text": prompt, "when": "now"} if engine == "pi" else prompt)
    while True:
        frame = receive(child)
        kind = frame["type"]
        if kind == "tool_call":
            calls += 1
            require(engine == "pi" and calls == 1 and prompt.startswith("Lookup ")
                    and not frame.get("subagent") and frame["call"] == f"call_{gateway.count}"
                    and frame["tool"] == TOOL
                    and frame["arguments"] == {"name": "sample"},
                    "Unexpected pi tool call")
            send(child, {"type": "tool_result", "id": frame["id"],
                         "text": read_sample(gateway.workspace), "is_error": False})
        elif kind == "mask":
            send(child, {"type": "masked", "id": frame["id"],
                         "texts": [s.replace(CANARY, MASKED) for s in frame["texts"]]})
        elif kind == "piece":
            # pi hands raw text to its host. Hold any possible suffix of the split canary.
            text += frame["text"]
            masked = text.replace(CANARY, MASKED)
            pending = max((n for n in range(1, len(CANARY)) if masked.endswith(CANARY[:n])), default=0)
            visible = masked[:len(masked) - pending]
            if first is None and visible:
                first = perf_counter_ns()
        elif kind == "settled":
            elapsed = perf_counter_ns() - start
            require(elapsed <= TURN_SECONDS * 1_000_000_000, "Turn exceeded time budget")
            require(frame["outcome"] == "completed", "Unsuccessful turn")
            if engine == "pi":
                require(calls == int(prompt.startswith("Lookup ")), "Wrong pi tool count")
            require(first is not None and start <= gateway.first_delta <= first, "Missing or premature text")
            return {"turn_ns": elapsed, "first_ns": first - start, "text": visible,
                    "delivery_ns": first - gateway.first_delta}
        elif kind == "usage":
            require(not frame["failed"] and frame["model"] == MODEL
                    and not frame.get("subagent") and not frame.get("compaction"),
                    "Unexpected pi usage")
        elif kind not in ("line", "rewrite"):
            # In particular, never grant pi's built-in tools an approval.
            raise GateError("Unexpected engine event")


def rss(pid, field):
    status = Path(f"/proc/{pid}/status").read_text()
    return int(next(line.split()[1] for line in status.splitlines() if line.startswith(field + ":")))


def read_sample(workspace):
    sample = workspace / "sample"
    require(not workspace.is_symlink() and list(workspace.iterdir()) == [sample]
            and not sample.is_symlink() and sample.is_file(), "Changed workspace layout")
    data = sample.read_bytes()
    require(data == SAMPLE.encode(), "Changed workspace fixture")
    return data.decode()


def session(exe, engine, prompts, key=None, long=False):
    samples = []
    with Gateway(prompts, key, engine) as gateway, tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        # Reject any pre-existing entry, including hidden directories, old
        # journals and symlinks, before writing even the first fixture byte.
        require(not root.is_symlink() and not any(root.iterdir()), "Stale run directory")
        workspace, home, state, tmp = (root / name for name in ("workspace", "home", "state", "tmp"))
        for folder in (workspace, home, state, tmp):
            folder.mkdir()
        (workspace / "sample").write_bytes(SAMPLE.encode())
        read_sample(workspace)
        gateway.workspace = workspace
        env = {"PATH": os.environ["PATH"], "HOME": home, "TMPDIR": tmp, "XDG_STATE_HOME": state}
        if engine == "pi":
            # The launcher starts the legacy session and keeps its state in XDG_STATE_HOME.
            command = [exe]
        else:
            # Avoid a test-name prefix on the first JSON frame on single-core hosts.
            command = [exe, "mock_gateway_session", "--exact", "--nocapture", "--format=terse"]
            env.update(ICARUS_GATE_DRIVER="1", ICARUS_BASE_URL=gateway.url, ICARUS_API_KEY=gateway.token)
        server = threading.Thread(target=gateway.serve_forever, args=(0.01,), daemon=True)
        with subprocess.Popen(command, env=env, cwd=workspace, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, text=True) as child:
            server.start()
            timer = threading.Timer(120, child.kill)
            timer.start()
            try:
                if engine == "pi":
                    open_pi(child, gateway)
                for pos, prompt in enumerate(prompts, 1):
                    deadline = threading.Timer(TURN_SECONDS, child.kill)
                    deadline.start()
                    try:
                        result = turn(child, prompt, engine, gateway)
                    finally:
                        deadline.cancel()
                    expected = answer(prompt).replace(CANARY, MASKED)
                    require(result["text"] == expected and 0 < result["first_ns"] <= result["turn_ns"],
                            f"{engine} failed output or timing check at turn {pos}")
                    if prompt.startswith("Lookup "):
                        result["tool_ns"] = gateway.tool_ns[-1]
                    samples.append(result)
                    if long and pos == WARM:
                        initial = rss(child.pid, "VmRSS")
                if long:
                    growth = rss(child.pid, "VmHWM") - initial
                    print(f"turns={len(prompts)} calls={len(gateway.tool_ns)} requests={gateway.count} "
                          f"peak_growth_kib={growth} limit_kib={RSS_LIMIT_KIB}")
                    require(growth <= RSS_LIMIT_KIB, "RSS ceiling exceeded")
                child.stdin.close()
                require(child.wait(timeout=10) == 0, "Engine failed during shutdown")
            finally:
                timer.cancel()
                if child.poll() is None:
                    child.kill()
                gateway.shutdown()
                server.join()
                require(gateway.error is None, gateway.error)
        require(gateway.count == len(gateway.steps), "Missing gateway requests")
        read_sample(workspace)
    return samples, gateway.version


def local(exe):
    # Linux CI samples the isolated driver's kernel high-water mark. Keep
    # exercising the full conversation on other hosts without procfs.
    samples, _ = session(exe, "icarus", [f"Lookup {n}" for n in range(TURNS)], long=sys.platform == "linux")
    require(len(samples) - WARM >= 100, "Long session too short")
    print("Mock session medians (ns):", {metric: median(row[metric] for row in samples[WARM:])
                                         for metric in ("tool_ns", "first_ns", "turn_ns")})


def binaries():
    # Resolve exact executables from Cargo, including when a custom target directory is in use.
    result = {}
    for package, targets in (("psyche-runtime", ["live_tools", "live_scenes", "live", "delegation",
                                                "child_actions", "dispatch"]),
                             ("psyche-record", ["damage"]),
                             # The runtime alone has no model, so the kit assembles the session.
                             ("icarus-kit", ["gate"])):
        command = ["cargo", "test", "--release", "--locked", "--no-run", "--message-format=json",
                   "-p", package]
        if package == "icarus-kit":
            command.extend(["--manifest-path", "tests/icarus-kit/Cargo.toml"])
        if package == "psyche-runtime":
            command.append("--lib")
        for target in targets:
            command.extend(["--test", target])
        for line in subprocess.check_output(command, text=True).splitlines():
            item = json.loads(line)
            if item.get("executable") and item["profile"]["test"]:
                result[item["target"]["name"]] = item["executable"]
    return result


def checks(bins):
    tests = {
        "dispatch": ["healthy_slot_reuses_its_thread_with_the_current_callers_runtime"],
        "psyche_runtime": ["live::workers::tests::benchmark_incremental_recovery",
                           "live::events::equiv_tests::a_streaming_session_is_bounded_and_loses_no_previews"],
        "live_tools": ["resumed_outward_call_reports_unknown_without_repeating_it",
                       "no_plugs_and_no_approval_never_release_an_outward_action",
                       "notices::an_unconfirmed_stop_says_so_and_later_that_it_is_over",
                       "auto_allowed_read_counts_successful_journal_appends"],
        "live_scenes": ["crashes::shell_messages", "crashes::shell_responses"],
        "live": ["interrupt::pending_model_stop_to_drop",
                 "a_session_cannot_open_or_replay_another_owners_record_without_plugs",
                 "a_broken_tool_stream_retries_without_replaying_or_running_the_call",
                 "live_masking_releases_decided_text_before_end_and_flushes_once",
                 "live_previews_protect_values_split_between_deltas"],
        "damage": ["deleted_journal_stops_the_session_without_recreating_the_file"],
        "child_actions": ["isolation::only_the_exact_task_reaches_the_question_and_child",
                          "isolation::a_private_note_copied_into_arguments_never_becomes_a_question_or_task",
                          "isolation::child_cannot_use_a_read_the_parent_cannot_make",
                          "isolation::reopening_an_old_private_call_neither_reissues_it_nor_starts_the_child"],
        "delegation": ["parallel::stop_waits_for_both_parallel_children_and_ends_output",
                       "refusal::wider_filter_cannot_expand_a_recorded_child_on_reopen",
                       "status::a_product_gets_its_own_field_back_unread_even_after_a_restart"],
    }
    for target, names in tests.items():
        command = [bins[target], "--exact", *names, "--test-threads=1"]
        if target in ("live", "psyche_runtime"):
            command.append("--nocapture")  # Report stop and scan timings.
        result = subprocess.run(command, stdout=subprocess.PIPE, text=True, timeout=60,
                                env={**os.environ, "ICARUS_STRICT_LATENCY": "1"})
        require(result.returncode == 0, f"Failed {target} checks")
        for name in names:
            require(f"test {name} ... ok" in result.stdout, f"Missing or skipped check: {name}")
        print(f"{target}: {len(names)} passed")
    local(bins["gate"])


def compare(icarus, pi, key=None):
    # Warm each session on the same tool and text requests, then time the same
    # positions in the conversation. Start each successive pair in reverse order.
    engines = {"icarus": icarus, "pi": pi}
    values = {engine: [] for engine in engines}
    words = ["BLUE", "RED", "GREEN", "GOLD", "WHITE"]
    version = None
    for index, word in enumerate(words):
        measured = [f"Lookup {word} with lookup_sample exactly once using name sample. "
                    f"Then reply exactly with {word} followed by a space and the label in the result."] if key else MOCK
        for engine in reversed(engines) if index % 2 else engines:
            samples, observed = session(engines[engine], engine, WARMUP + measured, key)
            if key:
                require(observed and (version is None or version == observed),
                        "Missing or mismatched provider model version")
                version = observed
            rows = samples[len(WARMUP):]
            row = {"first_ns": rows[-1]["first_ns"], "delivery_ns": rows[-1]["delivery_ns"],
                   "turn_ns": rows[0]["turn_ns"], "tool_ns": rows[0]["tool_ns"]}
            values[engine].append(row)
    failures = []
    for metric in values["pi"][0]:
        medians = {}
        for engine, records in values.items():
            samples = [row[metric] for row in records]
            medians[engine] = median(samples)
            print(f"{'live' if key else 'mock'} {engine} {metric} median={median(samples)} "
                  f"range={min(samples)}..{max(samples)} n={len(samples)} errors=0")
        # Compare local work even on live runs. Report network totals separately.
        if (not key or metric in ("tool_ns", "delivery_ns")) and medians["icarus"] > medians["pi"]:
            failures.append(metric)
    require(not failures, f"Icarus exceeded pi on {failures}")


def run_gate(pi, live):
    require(sys.platform == "linux", "The full RSS gate requires Linux.")
    bins = binaries()
    checks(bins)
    compare(bins["gate"], pi)
    if live:
        compare(bins["gate"], pi, credential())
    print("Four axes passed. Errors: 0")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ci", type=Path, help=argparse.SUPPRESS)
    parser.add_argument("--pi", type=Path, help="launcher of the built legacy runtime (see crates/runtime/README.md)")
    parser.add_argument("--live", action="store_true", help="add twenty paid Experiential requests")
    args = parser.parse_args()
    subprocess.run([sys.executable, Path(__file__).with_name("test_gate.py")], check=True)
    if args.ci:
        local(args.ci.resolve())
        return
    require(args.pi and args.pi.is_file(), "Supply --pi with a launcher of the legacy runtime")
    run_gate(args.pi.resolve(), args.live)


if __name__ == "__main__":
    try:
        main()
    except GateError as e:
        sys.exit(f"gate failed, errors=1: {e}")
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
        sys.exit("gate failed, errors=1: invalid engine response, build or process failure")
