"""scripts/ci/check_old_names.py: a name that gave way to a name of ARCHITECTURE.md fails when it comes back, and so does a misused "channel"."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "ci" / "check_old_names.py"
MAP = "table\twork.machines\tgoals.nodes\nfunction\twork.machine_has(uuid, text)\tgoals.node_has\nindex\twork.machines_pkey\tgoals.nodes_pkey\n"


def _env() -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    return env


def _git(repo: Path, *args: str) -> None:
    proc = subprocess.run(
        ["git", *args], cwd=repo, env=_env(), capture_output=True, text=True, encoding="utf-8",
        stdin=subprocess.DEVNULL, timeout=60, check=False,
    )
    assert proc.returncode == 0, (args, proc.stderr)


def _check(tmp_path: Path, files: dict[str, str]) -> subprocess.CompletedProcess[str]:
    root = tmp_path / "repo"
    root.mkdir()
    _git(root, "init", "-q", "-b", "main")
    for rel, text in {"crates/storage/postgres/renames.tsv": MAP, **files}.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
        _git(root, "add", "--", rel)
    return subprocess.run(
        [sys.executable, str(SCRIPT), "--root", str(root)], cwd=root, env=_env(), capture_output=True, text=True,
        encoding="utf-8", timeout=60, check=False,
    )


def test_the_new_names_pass(tmp_path: Path):
    proc = _check(tmp_path, {
        "src/a.rs": 'const Q: &str = "SELECT name FROM goals.nodes"; // the node polls /api/node\n',
        "docs/a.md": "A worker is a run in one of a node's slots. A web search engine is not ours.\n",
        "apps/a.ts": 'headers["X-Host-Token"] = token; settings.devices?.nodes;\n',
        "docs/m.md": "The cognition engine (`cognition-engine`, Moirai) and the world engine (`world-engine`, Cradle) are "
                     "modules; Icarus is the agent runtime and Mnemosyne the storage.\n",
        "docs/brand.md": "Moirai groups Clotho, Lachesis and Atropos. The code maps `lachesis`, `clotho` and `atropos`.\n",
    })
    assert proc.returncode == 0, proc.stderr


@pytest.mark.parametrize(("line", "kind"), [
    ('const Q: &str = "SELECT name FROM work.machines";', "store"),
    ("SELECT work.machine_has(m, 'gpu')", "store"),
    ("The machine speaks the runner protocol.", "program"),
    ('headers["X-Hermes-Session-Token"] = token;', "header"),
    ('fetch("/api/work/items")', "route"),
    ("if (run.no_machine) return;", "field"),
    ("See docs/api/work-client.yaml.", "file"),
    ("settings.devices?.workers ?? {}", "settings key"),
    ("use crate::work::RunId;", "module"),
    ("The memory engine keeps the pages.", "engine"),
    ('.map_err(|_| "unknown or unavailable Larnax skill")?;', "shown name"),
    ('fatal("RIYA received a different model")', "shown name"),
    ('format!("Invalid RIYA key: {why}")', "shown name"),
    ('fatal("Invalid or unsupported RIYA chat request")', "shown name"),
    ("Copy ${HERMES_SKILL_DIR}/templates/notes.md.", "placeholder"),
    ("echo X=1 > $HERMES_HOME/.env", "home"),
    ("cat ~/.hermes/config.yaml", "home"),
    ('home.join("profiles").join(agent)', "agent folder"),
    ("Skills live in `<home>/profiles/<agent>/skills`.", "agent folder"),
    ("INSERT INTO public.events (source, kind, id) VALUES ('work', $1, $2)", "events source"),
    ('if (event.source === "work") refresh();', "events source"),
    ('Refusal::bad_request("invalid_runner", "x")', "tool field"),
    ("A tier-3 decision needs why.", "tier"),
])
def test_an_old_name_fails_and_the_message_names_the_line(tmp_path: Path, line: str, kind: str):
    proc = _check(tmp_path, {"src/back.txt": f"fine\n{line}\n"})
    assert proc.returncode == 1, proc.stderr
    assert f"src/back.txt:2: old {kind} name" in proc.stderr


def test_an_index_name_of_the_map_is_not_an_old_store_name(tmp_path: Path):
    proc = _check(tmp_path, {"src/a.sql": "-- the index machines_pkey of goals.nodes, once work.machines_pkey_old\n"})
    assert proc.returncode == 0, proc.stderr


def test_what_already_ran_or_was_released_keeps_its_names(tmp_path: Path):
    old = "ALTER TABLE work.machines RENAME TO nodes; -- runner protocol\n"
    proc = _check(tmp_path, {
        "crates/storage/postgres/migrations/0207_nodes.sql": old,
        "CHANGELOG.md": old,
        "changelog.d/627.md": old,
        "ARCHITECTURE.md": old,
        "docs/ARCHITECTURE.md": old,
        "docs/MANIFESTO.ko.md": old,
    })
    assert proc.returncode == 0, proc.stderr


def test_a_migration_written_after_the_move_is_checked(tmp_path: Path):
    proc = _check(tmp_path, {"crates/storage/postgres/migrations/0209_next.sql": "ALTER TABLE work.machines ADD COLUMN note text;\n"})
    assert proc.returncode == 1
    assert "crates/storage/postgres/migrations/0209_next.sql:1: old store name 'work.machines'" in proc.stderr


def test_the_names_that_replaced_the_old_ones_pass(tmp_path: Path):
    proc = _check(tmp_path, {
        "src/a.rs": 'home.join("agents").join(agent); VALUES (\'goals\', $1, $2); Refusal::bad_request("invalid_tool", "x")\n',
        "src/b.md": "Copy ${HOST_SKILL_DIR}/x. A proxy judgment, the approval floor. `$PSYCHE_HOME/.env`. Tier 3 of the plan.\n",
    })
    assert proc.returncode == 0, proc.stderr


def test_a_listed_file_may_hold_only_the_kinds_it_is_listed_for(tmp_path: Path):
    listed = "crates/storage/postgres/migrations/0212_events_source_goals.sql"
    moved = "UPDATE public.events SET source = 'goals' WHERE source = 'work';\n"
    assert _check(tmp_path, {listed: moved}).returncode == 0
    (tmp_path / "b").mkdir()
    proc = _check(tmp_path / "b", {listed: moved + "-- x-hermes-session-token\n"})
    assert proc.returncode == 1
    assert "goals.sql:2: old header name" in proc.stderr and "goals.sql:1" not in proc.stderr


@pytest.mark.parametrize(("path", "text", "line", "words"), [
    ("docs/a.md", "# Push\n\nEvery notification channel obeys it.\n", 3, "notification channel"),
    ("docs/a.md", "Send it once through a permitted channel.\n", 1, "channel."),
    ("contracts/a.yaml", "get:\n  description: Rows for channel bridges.\n", 2, "channel bridges"),
    ("contracts/a.yaml", "get: {description: 'Rows for channel bridges.', x: 1}\n", 1, "channel bridges"),
    ("src/a.rs", "fn a() {}\n/// Kept until the release\n/// channel closes.\n", 3, "release channel"),
    ("src/a.ts", "const a = 1; /* the event channel */\n", 1, "event channel"),
    ("src/a.py", "a = 1  # the event channel\n", 1, "event channel"),
    ("crates/storage/postgres/migrations/0380_a.sql", "-- The event channel.\n", 1, "event channel"),
    # A backtick in a fence hides nothing after it, nor does an open one past its paragraph.
    ("docs/a.md", "```sh\necho `date`\n```\n\nThe event channel.\n\n```sh\nls\n```\n", 5, "event channel"),
    ("docs/a.md", "An open ` mark.\n\nThe event channel and `code`.\n", 3, "event channel"),
    ("contracts/a.yaml", "- description: Events\n    of the channel\n  name: channel\n", 2, "channel"),
    # The domain's own files hold the bare word, not a known misuse.
    ("docs/core/channels.md", "The channel bridges read it.\n", 1, "channel bridges"),
])
def test_channel_for_something_else_fails(tmp_path: Path, path: str, text: str, line: int, words: str):
    proc = _check(tmp_path, {path: text})
    assert proc.returncode == 1, proc.stderr
    assert f"{path}:{line}: misused word {words!r}" in proc.stderr
    assert proc.stderr.count(": misused word ") == 1, proc.stderr


def test_channel_for_an_outside_messenger_passes(tmp_path: Path):
    proc = _check(tmp_path, {
        "docs/a.md": "A channel message from a Slack channel. The `channels` domain, `memory.channel_passes` and "
                     "[it](core/channels.md) or [there](ci.md#the-word-channel). Delivery to public channels asks first.\n",
        "docs/core/channels.md": "Each channel has rooms.\n",
        "contracts/a.yaml": "  /channels/intake:\n    description: Intake of channel messages.\n    channel: {type: string}\n",
        "src/a.rs": "// Runs one pass of each channel reader.\n",
    })
    assert proc.returncode == 0, proc.stderr


def test_channel_in_code_is_not_prose(tmp_path: Path):
    proc = _check(tmp_path, {
        "src/a.rs": 'let (tx, rx) = oneshot::channel(); let url = "https://x/ // the event channel"; // ChannelReader\n',
        "src/a.ts": "const channel = `// the event channel`;\n",
    })
    assert proc.returncode == 0, proc.stderr


def test_channel_in_a_fence_or_an_api_schema_is_not_prose(tmp_path: Path):
    proc = _check(tmp_path, {
        "docs/a.md": "```rust\nlet channel = `x`;\n```\n\n- ~~~\n  the event channel\n  ~~~\n\n``a ` channel``\n",
        "contracts/a.yaml": "a: {title: {type: string, enum: [channel, mail]}}\n"
                                    "title:\n  type: object\n  properties:\n    channel: {type: string}\n",
    })
    assert proc.returncode == 0, proc.stderr


def test_a_listed_exception_may_use_channel_otherwise(tmp_path: Path):
    text = "The event channel.\n"
    proc = _check(tmp_path, {
        "CHANGELOG.md": text,
        "docs/ARCHITECTURE.md": text,
        "crates/storage/postgres/migrations/0379_a.sql": "-- " + text,
    })
    assert proc.returncode == 0, proc.stderr


def test_the_help_has_to_name_all_twelve_modules(tmp_path: Path):
    path = "apps/psyche-core/src/cli.rs"
    text = (REPO / path).read_text(encoding="utf-8")
    proc = _check(tmp_path, {path: text})
    assert proc.returncode == 0, proc.stderr
    modules = ("Core Slot", "Icarus", "Daedalus", "Clotho", "Lachesis", "Atropos", "Mnemosyne", "Themis", "Rhea",
               "Theia", "Phoebe", "Tethys")
    for module in modules:
        text = text.replace(module, "")
    other = tmp_path / "without"
    other.mkdir()
    proc = _check(other, {path: text})
    assert proc.returncode == 1
    for module in modules:
        assert f"missing official term {module}" in proc.stderr
