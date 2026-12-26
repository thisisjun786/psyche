"""Exercise the same entry point as Checks on small, real checkouts."""

import subprocess
import sys
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/ci/check_doc_paths.py"


def put(root, name, text=""):
    file = root / name
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text(text, encoding="utf-8")


def check(root):
    subprocess.run(["git", "init", "-q", root], check=True)
    result = subprocess.run([sys.executable, str(SCRIPT), "--root", root], text=True, capture_output=True)
    assert result.returncode in (0, 1), result.stderr
    assert not result.stderr
    return result


@pytest.mark.parametrize("guide", ["README.md", "sub/AGENTS.md", "nested/pkg/README.md",
                                    "docs/core/one.md", "docs/development/more/guide.md"])
def test_a_move_leaves_a_broken_path_even_when_the_old_root_disappears(tmp_path, guide):
    put(tmp_path, "storage-engine/src/lib.rs")
    put(tmp_path, guide, "# Store\n\nSee `storage-engine/src/lib.rs`.\nAlso `storage-engine/src`.\n")
    assert check(tmp_path).returncode == 0
    (tmp_path / "crates").mkdir()
    (tmp_path / "storage-engine").rename(tmp_path / "crates/storage-engine")
    result = check(tmp_path)
    assert result.returncode == 1
    assert f"{guide}:3:" in result.stdout and "storage-engine/src/lib.rs" in result.stdout
    assert f"{guide}:4: storage-engine/src" in result.stdout
    put(tmp_path, guide, "See `crates/storage-engine/src/lib.rs`.")
    assert check(tmp_path).returncode == 0


def test_relative_links_spans_images_and_root_paths(tmp_path):
    put(tmp_path, "pkg/src/lib.rs")
    put(tmp_path, "docs/guide (one).md")
    put(tmp_path, "docs/core/a.md", """
[guide](../guide%20%28one%29.md#top) and [again](<../guide (one).md> "title")
`pkg/src/lib.rs:10` and `../../pkg/src/` and [root](pkg/src/lib.rs)
[local](a.md?raw=true) and [heading](#here)
![picture](../gone.svg) and [other](missing)
[label]: ../other.md "description"
<img src="../../pkg/missing.png">
``pkg/wrong.rs`` and `./bad.rs`
""")
    result = check(tmp_path)
    assert result.returncode == 1
    assert [line.split(": ", 1)[1] for line in result.stdout.splitlines() if line.startswith("docs/")] == [
        "../gone.svg", "missing", "../other.md", "../../pkg/missing.png", "pkg/wrong.rs", "./bad.rs",
    ]


def test_ignore_non_repository_text(tmp_path):
    put(tmp_path, "docs/core/one.md", """
`cargo test --manifest-path pkg/Cargo.toml` and `cat src/fake.rs`
`docs/*.md` and `pkg/<role>/test.py` and [pattern](file*.txt)
`https://example.org/x.rs` [contact](mailto:a@example.org) [remote](//example.org/file)
`/tmp/no.rs` `~/config/no.json` `$HOME/a.md` `APP_HOME/data/` `3/5` `application/json`
[outside](../../../other/file.md) and `../../../other/file.rs`
<!-- [comment](unwritten.md) -->
`[syntax](example.md)`
```sh
echo `docs/absent.md`
[sample](nothing.md)
```
~~~
`docs/example.md`
~~~
""")
    put(tmp_path, "other/guide.md", "[not in scope](gone)")
    result = check(tmp_path)
    assert result.returncode == 0, result.stdout


def test_links_are_checked_even_when_the_label_is_code(tmp_path):
    put(tmp_path, "README.md", "[`old/file.rs`](gone.md)\n[guide](docs/guide(one).md)\n")
    put(tmp_path, "docs/guide(one).md")
    result = check(tmp_path)
    assert result.returncode == 1
    assert "README.md:1: gone.md" in result.stdout
    assert "README.md:2:" not in result.stdout


def test_explicit_local_path_cannot_fall_back_to_the_root(tmp_path):
    put(tmp_path, "src/main.rs")
    put(tmp_path, "pkg/README.md", "`./src/main.rs`\n[src](src/main.rs)\n")
    result = check(tmp_path)
    assert result.returncode == 1
    assert "pkg/README.md:1: ./src/main.rs" in result.stdout
    assert "pkg/README.md:2:" not in result.stdout


def test_extensionless_paths_and_directories(tmp_path):
    put(tmp_path, "pkg/build")
    put(tmp_path, "README.md", "`pkg/build/`\n`pkg/missing`\n`former-engine/`\n")
    result = check(tmp_path)
    assert result.returncode == 1
    assert "README.md:1: pkg/build/" in result.stdout
    assert "README.md:2: pkg/missing" in result.stdout
    assert "README.md:3: former-engine/" in result.stdout


def test_a_link_may_escape_punctuation(tmp_path):
    put(tmp_path, "README.md", "[guide](guide\\(one\\).md)\n[gone](gone\\(one\\).md)\n[ref]: guide\\(one\\).md\n")
    put(tmp_path, "guide(one).md")
    result = check(tmp_path)
    assert result.returncode == 1
    assert [line for line in result.stdout.splitlines() if line.startswith("README.md")] == ["README.md:2: gone(one).md"]


def test_a_question_mark_in_code_is_a_pattern_and_in_a_link_a_query(tmp_path):
    put(tmp_path, "docs/part1.md")
    put(tmp_path, "README.md", "`docs/part?.md`\n[one](docs/part1.md?raw=true)\n[two](docs/part2.md?raw=true)\n")
    result = check(tmp_path)
    assert result.returncode == 1
    assert [line for line in result.stdout.splitlines() if line.startswith("README.md")] == ["README.md:3: docs/part2.md"]


def test_nothing_inside_a_comment_of_several_lines_is_read(tmp_path):
    put(tmp_path, "README.md", "<!-- [a](a.md)\n[b](b.md) `docs/b.md`\n[c](c.md) --> [d](d.md)\n")
    result = check(tmp_path)
    assert result.returncode == 1
    assert [line for line in result.stdout.splitlines() if line.startswith("README.md")] == ["README.md:3: d.md"]
