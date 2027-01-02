# SPDX-License-Identifier: AGPL-3.0-only
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[2]


class SecurityNotice(unittest.TestCase):
    def test_first_screen_links_to_defaults_and_private_reporting(self):
        intro = (ROOT / "README.md").read_text().split("## Try it", 1)[0]
        self.assertIn("docs/decisions/0010-protect-the-act-not-the-tool.md", intro)
        self.assertIn("untrusted", intro)
        self.assertIn("(SECURITY.md)", intro)
        policy = (ROOT / "SECURITY.md").read_text()
        self.assertIn("https://github.com/thisisjun786/psyche/security/advisories/new", policy)
