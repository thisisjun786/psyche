"""scripts/ci/check_library_tests.py on a temp packs folder: which scripts count as tested."""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

from ruamel.yaml import YAML

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts" / "ci"))

import check_library_tests as clt


def _skill(root: Path, files: dict[str, str]) -> Path:
    for name, text in files.items():
        path = root / "p" / "skills" / "s" / "scripts" / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    return root


def test_a_script_no_test_reaches_fails_until_it_is_listed_with_a_reason(tmp_path):
    packs = _skill(tmp_path, {
        "find.mjs": 'import { walk } from "./walk.mjs";\n',
        "walk.mjs": "export const walk = 1;\n",
        "find.test.mjs": 'import { find } from "./find.mjs";\n',
        "run": "#!/usr/bin/env node\n",
        "test/cli.test.ts": 'spawn(path.join(here, "..", "run"));\n',
        "audit.sh": "#!/usr/bin/env bash\n",
    })
    assert clt.untested(packs) == ["p/skills/s/scripts/audit.sh"]
    assert clt.problems(packs, {}, wired=None)[0].startswith("crates/packs/p/skills/s/scripts/audit.sh:")
    assert clt.problems(packs, {"p/skills/s/scripts/audit.sh": "reads the live machine"}, wired=None) == []


def test_a_helper_without_a_test_reaches_nothing(tmp_path):
    packs = _skill(tmp_path, {"run.mjs": "", "fakes.test-helper.ts": 'import "./run.mjs";\n',
                               "test/drawn.ts": 'import "../run.mjs";\n'})
    assert clt.untested(packs) == ["p/skills/s/scripts/run.mjs"]


def test_a_listed_script_that_has_a_test_or_is_gone_fails(tmp_path):
    packs = _skill(tmp_path, {"find.mjs": "", "find.test.mjs": 'import "./find.mjs";\n'})
    assert len(clt.problems(packs, {"p/skills/s/scripts/find.mjs": "x", "p/skills/s/scripts/gone.sh": "x"})) == 2


def test_unwired_ts_or_nested_mjs_test_fails(tmp_path):
    packs = _skill(tmp_path, {
        "tool.ts": "export const x = 1;\n",
        "tool.test.ts": 'import "./tool.ts";\n',
        "sub/nested.mjs": "export const y = 2;\n",
        "sub/nested.test.mjs": 'import "./nested.mjs";\n',
    })
    assert clt.unwired_tests(packs) == [
        "p/skills/s/scripts/sub/nested.test.mjs",
        "p/skills/s/scripts/tool.test.ts",
    ]
    errors = clt.problems(packs, {})
    assert any("tool.test.ts: test file is not run by CI" in err for err in errors), errors
    assert any("sub/nested.test.mjs: test file is not run by CI" in err for err in errors), errors


def test_real_repository_passes_and_toolbox_runs_statechart_tests():
    proc = subprocess.run(
        [sys.executable, str(REPO / "scripts/ci/check_library_tests.py")],
        capture_output=True, text=True, check=False,
    )
    assert proc.returncode == 0, proc.stdout + proc.stderr
    workflow = YAML(typ="safe").load((REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8"))
    toolbox_steps = workflow["jobs"]["toolbox"]["steps"]
    assert any(
        step.get("working-directory") == "crates/packs/psys-pack-coding/skills/statechart/scripts"
        and "npm test" in step.get("run", "")
        for step in toolbox_steps
    )
