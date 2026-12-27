# SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
"""Run the evaluation adapter with synthetic credentials and a fake HTTPS peer."""

import importlib.util
import io
import json
import os
from pathlib import Path
import runpy
import socket
import ssl
import sys
import unittest
from unittest.mock import patch


SCRIPT = Path(__file__).with_name("experiential.py")
KEY = "test-only-credential"
PROMPTS = {"system": "private instructions", "user": "사용자 질문"}
ANSWER = "```json\n{}\n```"
CONFIG = f"""
providers:
  experiential:
    baseUrl: https://api.experientiallabs.ai/v1
    apiKey: {KEY}
"""
HAS_YAML = importlib.util.find_spec("yaml") is not None


def reply(content=ANSWER, usage=None):
    return json.dumps({
        "choices": [{"finish_reason": "stop", "message": {"content": content, "reasoning_content": "private reasoning"}}],
        "usage": usage,
    }).encode()


class AdapterTest(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch.dict(os.environ, {
            "HOME": "/test-home",
            "EXPERIENTIAL_API_KEY": KEY,
            "HTTPS_PROXY": "http://proxy.invalid",
        }, clear=True))
        self.config = self.enterContext(patch.object(Path, "read_text", autospec=True))
        self.https = self.enterContext(patch("http.client.HTTPSConnection"))
        self.connection = self.https.return_value
        self.response = self.connection.getresponse.return_value

    def invoke(self, body=b"", status=200, data=json.dumps(PROMPTS)):
        self.https.reset_mock()
        self.response.status = status
        self.response.read.side_effect = io.BytesIO(body).read
        stdin = io.TextIOWrapper(io.BytesIO(data.encode()), encoding="utf-8")
        stdout, stderr = io.StringIO(), io.StringIO()
        with patch.multiple(sys, stdin=stdin, stdout=stdout, stderr=stderr):
            with self.assertRaises(SystemExit) as exit:
                runpy.run_path(str(SCRIPT), run_name="__main__")
        return exit.exception.code, stdout.getvalue(), stderr.getvalue()

    def assert_failure(self, result, transient=False):
        code, out, err = result
        self.assertNotEqual(code, 0)
        self.assertEqual(code == 75, transient)
        self.assertEqual(out, "")
        self.assertTrue(err.strip())
        self.assertEqual(len(err.splitlines()), 1)
        for private in (KEY, *PROMPTS.values(), "private reasoning", "private error", "Traceback"):
            self.assertNotIn(private, err)

    def test_one_direct_fixed_request_and_only_the_reported_result(self):
        with patch.dict(sys.modules, yaml=None):
            code, out, err = self.invoke(reply(usage={"total_tokens": 29}))
        self.assertEqual((code, json.loads(out), err), (0, {"content": ANSWER, "tokens": 29}, ""))
        self.config.assert_not_called()
        self.https.assert_called_once()
        self.assertEqual(self.https.call_args.args, ("api.experientiallabs.ai",))
        self.assertGreater(self.https.call_args.kwargs["timeout"], 0)
        self.connection.request.assert_called_once()
        request = self.connection.request.call_args
        self.assertEqual(request.args, ("POST", "/v1/chat/completions"))
        self.assertEqual(request.kwargs["headers"]["Authorization"], "Bearer " + KEY)
        self.assertEqual(request.kwargs["headers"]["Content-Type"], "application/json")
        self.assertEqual(json.loads(request.kwargs["body"]), {
            "model": "deepseek-flash-latest",
            "reasoning_effort": "high",
            "max_tokens": 2048,
            "messages": [
                {"role": "system", "content": PROMPTS["system"]},
                {"role": "user", "content": PROMPTS["user"]},
            ],
        })

    def test_stage1_rejects_settings_drift_before_config_or_network(self):
        settings = dict(provider="experiential", model="deepseek-flash-latest",
                        reasoning_effort="high", max_tokens=2048)
        with patch.object(sys, "argv", [str(SCRIPT), "--stage1"]):
            for name in settings:
                data = json.dumps(dict(PROMPTS, settings={**settings, name: "different"}))
                self.assert_failure(self.invoke(data=data))
                self.config.assert_not_called()
                self.https.assert_not_called()

    @unittest.skipUnless(HAS_YAML, "optional PyYAML is unavailable")
    def test_stage1_uses_only_omp_and_sends_the_frozen_settings(self):
        settings = dict(model="deepseek-flash-latest", reasoning_effort="high", max_tokens=2048)
        data = json.dumps(dict(PROMPTS, settings=dict(settings, provider="experiential")))
        os.environ["EXPERIENTIAL_API_KEY"] = "ignored"
        self.config.return_value = CONFIG
        with patch.object(sys, "argv", [str(SCRIPT), "--stage1"]):
            for response in (reply(), json.dumps(dict(json.loads(reply()), model="other")).encode()):
                self.assert_failure(self.invoke(response, data=data))
            response = json.dumps(dict(json.loads(reply()), model=settings["model"])).encode()
            code, out, _ = self.invoke(response, data=data)
            self.assertEqual(code, 0)
            self.assertEqual(json.loads(out)["model"], settings["model"])
        sent = self.connection.request.call_args.kwargs
        self.assertEqual(sent["headers"]["Authorization"], "Bearer " + KEY)
        body = json.loads(sent["body"])
        self.assertEqual(body.pop("messages"), [
            {"role": role, "content": text} for role, text in PROMPTS.items()
        ])
        self.assertEqual(body, settings)

    def test_only_known_nonnegative_integer_totals_count(self):
        for usage in (None, {}, {"prompt_tokens": 4, "completion_tokens": 8},
                      {"total_tokens": -1}, {"total_tokens": True}, {"total_tokens": "5"}):
            with self.subTest(usage=usage):
                code, out, err = self.invoke(reply(usage=usage))
                self.assertEqual((code, json.loads(out)["tokens"], err), (0, None, ""))
        self.assertEqual(json.loads(self.invoke(reply(usage={"total_tokens": 0}))[1])["tokens"], 0)

    def test_invalid_input_never_reads_config_or_sends(self):
        del os.environ["EXPERIENTIAL_API_KEY"]
        for data in ("private error", "[]", "{}", '{"user":2,"system":"x"}',
                     json.dumps(PROMPTS) * 2, json.dumps({**PROMPTS, "model": "other"})):
            with self.subTest(data=data):
                self.assert_failure(self.invoke(data=data))
                self.config.assert_not_called()
                self.https.assert_not_called()

    @unittest.skipUnless(HAS_YAML, "optional PyYAML is unavailable")
    def test_only_the_matching_provider_can_supply_a_key(self):
        del os.environ["EXPERIENTIAL_API_KEY"]
        self.config.return_value = CONFIG
        self.assertEqual(self.invoke(reply())[0], 0)
        self.assertEqual(self.config.call_args.args[0], Path("/test-home/.omp/agent/models.yml"))
        headers = self.connection.request.call_args.kwargs["headers"]
        self.assertEqual(headers["Authorization"], "Bearer " + KEY)
        for config in (CONFIG.replace("/v1", "/v1/other"), CONFIG.replace("baseUrl", "missing"),
                       CONFIG.replace("experiential:", "other:"), CONFIG.replace(KEY, "true"),
                       CONFIG + "unused: !!python/tuple [1]", f"private error: [{KEY}"):
            with self.subTest(config=config):
                self.config.return_value = config
                self.assert_failure(self.invoke())
                self.https.assert_not_called()

    def test_missing_loader_or_bad_key_stops_before_connecting(self):
        del os.environ["EXPERIENTIAL_API_KEY"]
        self.config.return_value = CONFIG
        with patch.dict(sys.modules, yaml=None):
            self.assert_failure(self.invoke())
            self.https.assert_not_called()
        for value in (" ", KEY + "\r\nX-Injected: private error"):
            os.environ["EXPERIENTIAL_API_KEY"] = value
            self.assert_failure(self.invoke())
            self.https.assert_not_called()

    def test_no_redirect_retry_or_error_body_logging(self):
        for status in (301, 307, 400, 401, 403, 408, 429, 500, 501, 502, 503, 504):
            with self.subTest(status=status):
                result = self.invoke(("private error " + KEY).encode(), status=status)
                self.assert_failure(result, transient=status in (408, 429, 500, 502, 503, 504))
                self.connection.request.assert_called_once()
                self.response.read.assert_not_called()
                self.connection.close.assert_called_once()

    def test_only_temporary_transport_errors_allow_retry(self):
        detail = KEY + " private error"
        for error, transient in (
            (TimeoutError(detail), True),
            (ConnectionResetError(detail), True),
            (socket.gaierror(socket.EAI_AGAIN, detail), True),
            (socket.gaierror(socket.EAI_NONAME, detail), False),
            (ssl.SSLCertVerificationError(detail), False),
            (RuntimeError(detail), False),
        ):
            with self.subTest(error=type(error)):
                self.connection.getresponse.side_effect = error
                self.assert_failure(self.invoke(), transient=transient)
                self.connection.request.assert_called_once()
                self.connection.close.assert_called_once()

    def test_a_nested_json_escape_cannot_reflect_a_credential(self):
        encoded = json.dumps({"answer": KEY}).replace("test", "\\u0074est")
        self.assert_failure(self.invoke(reply(encoded)))
        self.assert_failure(self.invoke(reply("```json\n" + encoded + "\n```")))
        self.assert_failure(self.invoke(reply("```json\u00a0" + encoded + "\u2003```")))

    def test_duplicate_fields_cannot_hide_an_escaped_credential(self):
        encoded = json.dumps(KEY).replace("test", "\\u0074est")
        self.assertNotIn(KEY, encoded)
        duplicate = '{"answer":' + encoded + ',"answer":null,"sources":[]}'
        content = "```json\u00a0" + duplicate + "\u2003```"
        code, out, err = self.invoke(reply(content, {"total_tokens": 27}))
        self.assertEqual((code, json.loads(out), err), (0, {"content": "", "tokens": 27}, ""))

    @unittest.skipUnless(HAS_YAML, "optional PyYAML is unavailable")
    def test_duplicate_answer_preserves_stage1_receipt_but_ambiguous_usage_fails(self):
        settings = dict(provider="experiential", model="deepseek-flash-latest",
                        reasoning_effort="high", max_tokens=2048)
        data = json.dumps(dict(PROMPTS, settings=settings))
        self.config.return_value = CONFIG
        duplicate = '{"answer":null,"answer":null,"sources":[]}'
        envelope = json.loads(reply(duplicate, {"total_tokens": 27}))
        raw = json.dumps(dict(envelope, model=settings["model"])).encode()
        with patch.object(sys, "argv", [str(SCRIPT), "--stage1"]):
            code, out, err = self.invoke(raw, data=data)
            self.assertEqual((code, err), (0, ""))
            self.assertEqual(json.loads(out), {"content": "", "tokens": 27, "model": settings["model"]})
            ambiguous = raw.replace(b'"total_tokens": 27', b'"total_tokens": 27, "total_tokens": 1')
            self.assert_failure(self.invoke(ambiguous, data=data))

    def test_uninspectable_json_preserves_only_usage(self):
        code, out, _ = self.invoke(reply("unparseable", {"total_tokens": 27}))
        self.assertEqual((code, json.loads(out)), (0, {"content": "", "tokens": 27}))

    def test_a_cut_off_reply_is_not_an_answer(self):
        self.assert_failure(self.invoke(reply().replace(b'"stop"', b'"length"')))

    def test_malformed_oversized_and_reflected_answers_are_never_printed(self):
        oversized = reply() + b" " * (1024 * 1024)
        for body in (b"private error", b"\xff", b'{"choices":[]}', reply(None),
                     reply(f"echo {KEY}").replace(b"test", b"\\u0074est"), oversized):
            with self.subTest(size=len(body)):
                self.assert_failure(self.invoke(body))
                limit, = self.response.read.call_args.args
                self.assertTrue(0 < limit <= 1024 * 1024 + 1)


if __name__ == "__main__":
    unittest.main()
