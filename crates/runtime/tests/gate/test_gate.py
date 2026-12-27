# SPDX-License-Identifier: MIT
"""Negative controls for the gate itself. Loopback only, no accounts."""
import io
import json
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import Mock, patch

import gateway
import run


class GateTests(unittest.TestCase):
    def test_every_request_must_match_the_task_and_exact_read_grant(self):
        tool = {"name": "lookup_sample", "description": "Handle a sample.",
                "input_schema": {"type": "object", "properties": {"name": {"type": "string"}},
                                 "required": ["name"], "additionalProperties": False}}
        body = {"model": "deepseek-flash-latest", "max_tokens": 20384, "stream": True,
                "output_config": {"effort": "high"}, "system": "Answer briefly.",
                "messages": [{"role": "user", "content": "Lookup sample"}], "tools": [tool]}
        for change in ({"model": "other"}, {"max_tokens": 2048}, {"system": "Different"},
                       {"messages": [{"role": "user", "content": "Lookup something else"}]},
                       {"output_config": {}}, {"output_config": {"effort": "low"}},
                       {"thinking": {"type": "disabled"}}, {"tools": []}, {"tools": [tool, tool]},
                       {"tools": [tool, {"name": "write"}]},
                       {"tools": [{**tool, "input_schema": {"type": "object"}}]}):
            with self.subTest(change=change), gateway.Gateway(["Lookup sample"]) as server:
                with self.assertRaises(gateway.GateError):
                    server.reply({**body, **change})
        with gateway.Gateway(["Lookup sample"]) as server:
            self.assertEqual(server.reply(body), ("Lookup sample", True))
        with gateway.Gateway(["Warm stream"]) as server:
            with self.assertRaises(gateway.GateError):
                server.reply({**body, "messages": [{"role": "user", "content": "Warm stream"}],
                              "tools": []})

    def test_pi_high_budget_and_only_the_known_denied_catalog(self):
        catalog = [{"name": name} for name in
                   "read bash edit glob grep task wait todo web_search write".split()]
        sample = {"name": "lookup_sample", "description": "Handle a sample.",
                  "input_schema": gateway.FUNCTION["parameters"]}
        body = {"model": "deepseek-flash-latest", "max_tokens": 20384, "stream": True,
                "thinking": {"type": "enabled", "budget_tokens": 16384, "display": "summarized"},
                "system": "Answer briefly.", "tools": catalog + [sample]}
        gateway.validate_request(body, "pi")
        for change in ({"thinking": {"type": "disabled"}},
                       {"thinking": {"type": "enabled", "budget_tokens": 8192}},
                       {"tools": catalog}, {"tools": catalog + [sample, sample]},
                       {"tools": catalog + [sample, {"name": "upload"}]}):
            with self.subTest(change=change), self.assertRaises(gateway.GateError):
                gateway.validate_request({**body, **change}, "pi")

    def test_pi_never_authorizes_catalog_tools_or_subagents(self):
        for frame in ({"type": "ask", "tool": "read"}, {"type": "unasked"},
                      {"type": "command_started"}, {"type": "read"}, {"type": "subagent"},
                      {"type": "tool_call", "tool": "lookup_sample", "subagent": True,
                       "arguments": {"name": "sample"}}):
            with self.subTest(frame=frame), patch.object(run, "send") as send, \
                    patch.object(run, "receive", side_effect=[frame]):
                with self.assertRaises(gateway.GateError):
                    run.turn(None, "Lookup sample", "pi", None)
                self.assertEqual(send.call_count, 1)

    def test_dirty_sample_read_fails_even_after_a_clean_start(self):
        with tempfile.TemporaryDirectory() as root:
            work = Path(root)
            sample = work / "sample"
            sample.write_bytes(b"sample data")
            self.assertEqual(run.read_sample(work), "sample data")
            sample.write_bytes(b"old data")
            with self.assertRaises(gateway.GateError):
                run.read_sample(work)
            sample.write_bytes(b"sample data")
            (work / ".old").mkdir()
            (work / ".old" / "log").touch()
            with self.assertRaises(gateway.GateError):
                run.read_sample(work)

    def test_stale_files_and_journals_rejected_before_launch(self):
        for name in ("workspace/.history", "workspace/nested/.old", "home/.cache/past",
                     "state/logs/.old/run.jsonl", "tmp/journal", ".log", "workspace/sample"):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as root:
                path = Path(root) / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text("old data")
                with patch.object(run.tempfile, "TemporaryDirectory") as temp, \
                        patch.object(run.subprocess, "Popen") as launch:
                    temp.return_value.__enter__.return_value = root
                    with self.assertRaises(gateway.GateError):
                        run.session(None, "pi", run.MOCK)
                    launch.assert_not_called()
                self.assertEqual(path.read_text(), "old data")

    def test_fresh_launch_separates_home_state_and_workspace_for_each_engine(self):
        roots = []

        def inspect(_command, *, cwd, env, **_kwargs):
            roots.append(cwd.parent)
            self.assertEqual((cwd / "sample").read_bytes(), b"sample data")
            self.assertEqual(set(cwd.iterdir()), {cwd / "sample"})
            homes = [env[key] for key in ("HOME", "XDG_STATE_HOME", "TMPDIR")]
            self.assertEqual(len(set(homes + [cwd])), 4)
            for folder in homes:
                self.assertEqual(folder.parent, cwd.parent)
                self.assertFalse(any(folder.iterdir()))
                (folder / ".log").write_text("this run")
            if "LINA_AGENT_RUNTIME_HOME" in env:
                self.assertEqual(env["LINA_AGENT_RUNTIME_HOME"], env["XDG_STATE_HOME"])
            raise InterruptedError

        with patch.object(run.subprocess, "Popen", inspect):
            for engine in ("pi", "icarus", "pi"):
                with self.assertRaises(InterruptedError):
                    run.session(None, engine, run.MOCK)
                self.assertFalse(roots[-1].exists())
        self.assertEqual(len(set(roots)), 3)

    def test_turn_deadline_applies_to_both_engines(self):
        for engine in ("icarus", "pi"):
            with self.subTest(engine=engine), gateway.Gateway(["Warm stream"]) as server:
                server.first_delta = 2
                frames = [{"type": "piece", "text": "Ready."},
                          {"type": "settled", "outcome": "completed"}]
                with patch.object(run, "send"), patch.object(run, "receive", side_effect=frames), \
                        patch.object(run, "perf_counter_ns", side_effect=[1, 3, 60_000_000_002]):
                    with self.assertRaises(gateway.GateError):
                        run.turn(None, "Warm stream", engine, server)

    def test_live_key_comes_only_from_omp_experiential(self):
        yaml = Mock()
        provider = {"apiKey": "fixture", "baseUrl": "https://api.experientiallabs.ai/v1"}
        yaml.safe_load.return_value = {"providers": {"experiential": provider}}
        with tempfile.TemporaryDirectory() as root, patch.object(Path, "home", return_value=Path(root)), \
                patch.dict("sys.modules", {"yaml": yaml}), patch("os.environ", {"EXPERIENTIAL_API_KEY": "other"}):
            path = Path(root) / ".omp/agent/models.yml"
            path.parent.mkdir(parents=True)
            path.write_text("fixture")
            self.assertEqual(gateway.credential(), "fixture")
            provider["baseUrl"] = "https://other.invalid/v1"
            with self.assertRaises(SystemExit):
                gateway.credential()

    def test_live_request_and_provider_identity(self):
        call = {"function": {"name": "lookup_sample", "arguments": '{"name":"sample"}'}}
        choice = {"finish_reason": "tool_calls", "message": {"tool_calls": [call]}}
        for model in (None, "", "deepseek-flash-v1", "deepseek-flash-latest"):
            response = io.BytesIO(json.dumps({"model": model, "choices": [choice]}).encode())
            response.status = 200
            with patch.object(gateway, "HTTPSConnection") as http:
                http.return_value.getresponse.return_value = response
                if model != "deepseek-flash-latest":
                    with self.assertRaises(gateway.GateError):
                        gateway.live_call("fixture", "Lookup sample")
                    continue
                _, version = gateway.live_call("fixture", "Lookup sample")
                self.assertEqual(version, (model, None))
                body = json.loads(http.return_value.request.call_args.args[2])
                self.assertEqual(body["model"], "deepseek-flash-latest")
                self.assertEqual(body["reasoning_effort"], "high")
                self.assertEqual(body["max_tokens"], 2048)
                self.assertEqual(body["tools"], [{"type": "function", "function": gateway.FUNCTION}])

    def test_provider_version_must_match_across_pairs(self):
        def sample(_exe, engine, prompts, _key):
            row = {"first_ns": 10, "delivery_ns": 5, "turn_ns": 30, "tool_ns": 20}
            return [row] * len(prompts), next(versions)
        for changed in (None, ("flash-v2", None), ("deepseek-flash-latest", "new")):
            versions = iter([("deepseek-flash-latest", None)] * 3 + [changed] * 7)
            with patch.object(run, "session", sample), self.assertRaises(gateway.GateError):
                run.compare(None, None, "fixture")

    def test_each_latency_can_fail_independently_and_a_tie_passes(self):
        def sample(_exe, engine, prompts, _key):
            row = {"first_ns": 10, "delivery_ns": 5, "turn_ns": 30, "tool_ns": 20}
            if slower and engine == "icarus":
                row[slower] += 1
            return [row] * len(prompts), ("deepseek-flash-latest", None) if _key else None

        with patch.object(run, "session", sample), redirect_stdout(io.StringIO()):
            slower = None
            run.compare(None, None)
            for slower in ("first_ns", "turn_ns", "tool_ns", "delivery_ns"):
                with self.assertRaisesRegex(gateway.GateError, slower):
                    run.compare(None, None)
                if slower in ("tool_ns", "delivery_ns"):
                    with self.assertRaisesRegex(gateway.GateError, slower):
                        run.compare(None, None, "fixture")
                else:
                    run.compare(None, None, "fixture")

    def test_live_transport_requires_correct_text_stop_and_terminator(self):
        def read(word, reason, end, model="deepseek-flash-latest"):
            choice = {"delta": {"content": word}, "finish_reason": reason}
            data = "data: " + json.dumps({"model": model, "choices": [choice]}) + "\n"
            response = io.BytesIO((data + end).encode())
            response.status = 200
            with patch.object(gateway, "HTTPSConnection") as http:
                http.return_value.getresponse.return_value = response
                messages = [{"tool_calls": [{"id": "test"}]}]
                version = ("deepseek-flash-latest", None)
                return list(gateway.live_deltas("fixture", messages, "RED", version, "sample data"))

        done = "data: [DONE]\n"
        self.assertEqual(read("RED", "stop", done), ["RED"])
        for case in [("BLUE", "stop", done), ("RED", "length", done), ("RED", "stop", ""),
                     ("RED", "stop", done, "flash-v2"), ("RED", "stop", done, None)]:
            with self.assertRaises(gateway.GateError):
                read(*case)


if __name__ == "__main__":
    unittest.main()
