# SPDX-License-Identifier: MIT
"""Negative controls for the gate itself. No sockets or accounts."""
import io
import json
import unittest
from contextlib import redirect_stdout
from unittest.mock import patch

import gateway
import run


class GateTests(unittest.TestCase):
    def test_each_latency_can_fail_independently_and_a_tie_passes(self):
        def sample(_exe, engine, prompts, _key):
            row = {"first_ns": 10, "delivery_ns": 5, "turn_ns": 30, "tool_ns": 20}
            if slower and engine == "icarus":
                row[slower] += 1
            return [row] * len(prompts)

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
        def read(word, reason, end):
            choice = {"delta": {"content": word}, "finish_reason": reason}
            data = "data: " + json.dumps({"choices": [choice]}) + "\n"
            response = io.BytesIO((data + end).encode())
            response.status = 200
            with patch.object(gateway, "HTTPSConnection") as http:
                http.return_value.getresponse.return_value = response
                messages = [{"tool_calls": [{"id": "test"}]}]
                return list(gateway.live_deltas("fixture", messages, "RED"))

        done = "data: [DONE]\n"
        self.assertEqual(read("RED", "stop", done), ["RED"])
        for case in [("BLUE", "stop", done), ("RED", "length", done), ("RED", "stop", "")]:
            with self.assertRaises(gateway.GateError):
                read(*case)


if __name__ == "__main__":
    unittest.main()
