"""Tests for scripts/ci/check_frame_drift.py."""

from __future__ import annotations

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "ci" / "check_frame_drift.py"
RUST_REL = "core/src/adapters/wire/frame.rs"


def _run_cli(repo: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(SCRIPT), "--repo", str(repo)],
        capture_output=True,
        text=True,
        check=False,
    )


def _write_repo(tmp: Path, rust_src: str) -> Path:
    rust_path = tmp / RUST_REL
    rust_path.parent.mkdir(parents=True, exist_ok=True)
    rust_path.write_text(rust_src, encoding="utf-8")
    return tmp


class CheckFrameDriftTests(unittest.TestCase):
    def test_real_repository_checkout_passes(self) -> None:
        proc = _run_cli(ROOT)
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)

    def test_fails_closed_on_missing_or_unparseable_definitions(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = _write_repo(Path(td), "pub struct Nothing {}\n")
            proc = _run_cli(repo)
            self.assertEqual(proc.returncode, 1)
            self.assertIn("failed to parse frame definitions", proc.stderr)

    def test_detects_frame_name_only_in_from_engine(self) -> None:
        rust_src = (ROOT / RUST_REL).read_text(encoding="utf-8")
        with tempfile.TemporaryDirectory() as td:
            repo = _write_repo(
                Path(td),
                rust_src.replace("    Held,", "    Held,\n    RustPing,", 1),
            )
            proc = _run_cli(repo)
            self.assertEqual(proc.returncode, 1)
            self.assertIn('engine->core: frame "rust_ping" exists only in FromEngine', proc.stderr)

    def test_detects_frame_name_only_in_known(self) -> None:
        rust_src = (ROOT / RUST_REL).read_text(encoding="utf-8")
        with tempfile.TemporaryDirectory() as td:
            repo = _write_repo(
                Path(td),
                rust_src.replace('"noted", "steered",', '"noted", "steered", "ghost",', 1),
            )
            proc = _run_cli(repo)
            self.assertEqual(proc.returncode, 1)
            self.assertIn('engine->core: frame "ghost" exists only in KNOWN', proc.stderr)

    def test_fails_closed_when_known_is_missing(self) -> None:
        rust_src = (ROOT / RUST_REL).read_text(encoding="utf-8")
        start = rust_src.find("    const KNOWN:")
        end = rust_src.find("];", start)
        self.assertNotEqual(start, -1)
        self.assertNotEqual(end, -1)
        rust_src = rust_src[:start] + rust_src[end + 2 :]
        with tempfile.TemporaryDirectory() as td:
            repo = _write_repo(Path(td), rust_src)
            proc = _run_cli(repo)
            self.assertEqual(proc.returncode, 1)
            self.assertIn("failed to parse frame definitions", proc.stderr)
            self.assertIn("KNOWN", proc.stderr)


if __name__ == "__main__":
    unittest.main()
