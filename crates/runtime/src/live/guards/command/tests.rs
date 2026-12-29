// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

fn all(expected: Effect, commands: &[&str]) {
    for command in commands {
        assert_eq!(effect(command), expected, "{command}");
    }
}

#[test]
fn inspection_neither_checks_nor_changes_the_work() {
    all(
        Look,
        &[
            "",
            "ls -la src",
            "pwd",
            "cat a.rs | head -20",
            "tail -n 5 log; wc -l log",
            "stat job.py",
            "echo done",
            "echo 'cargo test > log'",
            "echo \"a > b; rm c\"",
            "echo sed -i",
            "grep -rn 'fn main' src 2>/dev/null",
            "ls missing 2>&1 || true",
            "sed -n '1,20p' a.rs",
            "sed -es/i/x/ a.rs",
            "awk '$1 > 2' data",
            "find . -name '*.rs' -exec wc -l {} +",
            "find . -name '*.rs' | xargs -n 1 cat",
            "cd src && ls # cargo test",
            "for f in *.rs; do cat $f; done",
            "if [ -f a ]; then echo yes; fi",
            "bash -lc 'ls -la'",
            "FOO=1 ls",
            "echo $(date) $((1 + 2))",
            "cat <<EOF\ncargo test\nEOF",
            "python3 --version",
            "command -v cargo",
            "/bin/ls",
            "ls > /dev/null",
            "rm -rf /tmp/scratch",
            "echo x | tee /dev/null",
            "case $x in a) ls;; b | c) pwd;; *) echo no;; esac",
            "case $x in\n  start)\n    ls\n    ;;\n  *) pwd ;;\nesac",
            "/usr/bin/env ls",
            "sudo -u user ls",
            "timeout -s KILL 5 ls",
            "find . | xargs -I F cat F",
            "time -p ls",
            "ls >&2",
            "bash -ce 'ls'",
            "find . -exec cat {} \\; -exec wc {} +",
            "[[ b > a ]]",
            "if [[ $a < b && ( $c > d || -f e ) ]]; then ls; fi",
            "((a > b)) && ls",
            "for ((i = 0; i < 3; i++)); do echo $i; done",
            "cat <<EOF\n$(date) `pwd` \\$(rm a) \\`rm a\\`\nEOF",
            "cat <<'EOF'\n$(printf new > a.rs)\nEOF",
            "sort -t o -k 2 data.csv | uniq",
            "sort -to data.csv",
            "uniq -c -f 1 data.csv",
            "sed 's/a/w b/' a.rs",
            "sed -n '/w /p' a.rs",
            "awk '$1 > \"b\" {print $2}' data",
            "awk '{print > \"/dev/stderr\"}' data",
        ],
    );
}

#[test]
fn git_does_not_run_the_work() {
    all(
        Look,
        &[
            "git status",
            "git diff HEAD~1",
            "git --no-pager log -3",
            "git -C repo show",
            "git add -A && git commit -m \"$(cat <<'EOF'\nRun the tests\nEOF\n)\"",
            "git checkout -b topic",
            "git switch --create topic HEAD",
            "git rm --cached a.rs",
            "git clean -n",
            "git format-patch --stdout HEAD~1",
            "git submodule status",
            "git bisect log",
            "git restore --staged a.rs",
            "git apply --check a.patch",
            "git --git-dir repo status",
            "git stash list",
        ],
    );
    all(
        Change,
        &[
            "git checkout -- a.rs",
            "git checkout -b topic HEAD~1",
            "git switch -c topic origin/main",
            "git clean -fd",
            "git format-patch HEAD~1",
            "git archive -o a.tar HEAD",
            "git submodule update --init",
            "git bisect good",
            "git -C repo apply a.patch",
            "git reset --hard",
            "git stash pop",
            "git stash",
            "git diff --output=a.patch",
            "git stash push -m wip",
            "git --work-tree app checkout -- a.rs",
        ],
    );
}

#[test]
fn builds_tests_scripts_and_unknown_programs_check_the_work() {
    all(
        Run,
        &[
            "cargo test",
            "cargo test 2>&1 | tail -20",
            "cargo test > log 2>&1; cat log",
            "make && ls",
            "RUST_LOG=debug timeout 60 cargo run",
            "npm test | tee test.log",
            "python3 job.py > report",
            "python3 -m pytest -q",
            "python3 -c 'import job; print(job.main())'",
            "python3 - <<'EOF'\nimport job\nassert job.main() == 42\nEOF",
            "./test",
            "./run.sh",
            "bash check.sh",
            "bash -c 'cd app && npm test'",
            "bash <<EOF\ncargo test\nEOF",
            "sh -n run.sh",
            "echo \"$(cargo test)\"",
            "(cd app && make) > log",
            "for t in a b; do ./run $t; done > log",
            "find tests -name '*.sh' -exec bash {} \\;",
            "ls tests | xargs -I{} python3 {}",
            "cat input |\n  ./solve",
            "some-unknown-tool --check",
            "case $x in a) ls;; b) cargo test;; esac",
            "case $(./run) in a) ls;; esac",
            "sudo -u user make",
            "time -p cargo test",
            "cargo test >&log",
            "bash -cx 'cargo test'",
            "find . -exec sed -i s/a/b/ {} \\; -exec python3 {} \\;",
            "cargo test; [[ b > a ]]",
            "[[ -f a ]] && cargo test",
            "cat <<EOF\n$(cargo test)\nEOF",
            "sed -i s/a/b/ a.rs && cargo test",
            "cat > a.py <<'EOF'\nprint(1)\nEOF\npython3 a.py",
            // Unreadable commands keep the benefit of the doubt.
            "ls 'unterminated",
        ],
    );
}

#[test]
fn commands_that_write_files_leave_the_work_unchecked() {
    all(
        Change,
        &[
            "echo x > a.rs",
            "echo x >> a.rs",
            "printf x >| a.rs",
            "> a.rs",
            "cat > a.py <<'EOF'\nimport os\nif 2 > 1: print(\"it's\")\nEOF",
            "cat <<-EOF > a.py\n\tx\n\tEOF\nls",
            "cat a | tee b",
            "sed -i 's/a/b/' a.rs",
            "sed -Ei.bak 's/a/b/' a.rs",
            "sed --in-place s/a/b/ a.rs",
            "perl -pi -e s/a/b/ a.rs",
            "grep -l a src | xargs sed -i s/a/b/",
            "find . -name '*.rs' -exec sed -i s/a/b/ {} +",
            "find . -name '*.bak' -delete",
            "mv a b",
            "cp /tmp/a src/a",
            "rm a",
            "mkdir -p src",
            "touch a",
            "chmod +x run.sh",
            "patch -p1 < fix.diff",
            "sudo cp a b",
            "bash -ce 'echo x > a.rs'",
            "find . -exec cat {} \\; -exec sed -i s/a/b/ {} +",
            "python3 -Bc 'open(\"a\", \"w\")'",
            "cat <<EOF\n$(printf new > a.rs)\nEOF",
            "cat <<EOF\n`rm a`\nEOF",
            "[[ -f a ]] > a.rs",
            "((a > b)) && rm a",
            "sort -o data.csv data.csv",
            "sort -uodata.csv data.csv",
            "sort --output=data.csv data.csv",
            "tree -o files.txt",
            "uniq input.csv output.csv",
            "sort a | uniq - output.csv",
            "sed -n '1,5w out.txt' a.rs",
            "sed 's/a/b/gw out.txt' a.rs",
            "find . -fprint files.txt",
            "awk '{print $1 > \"out.txt\"}' data",
            "sudo -u user cp a b",
            "/usr/bin/xargs sed -i s/a/b/ < files",
            "echo x >&a.rs",
            "case $x in a) rm b;; esac",
            "bash -c 'echo x > a'",
            "for f in *.rs; do sed -i s/a/b/ $f; done",
            "python3 -c 'open(\"made\", \"w\").write(\"x\")'",
            "python3 -c \"open(\\\"made\\\", \\\"w\\\")\" | cat",
            "python3 - <<'EOF'\nfrom pathlib import Path\nPath('a').write_text('x')\nEOF",
            "node -e \"fs.writeFileSync('a', 'x')\"",
            "cargo test && sed -i s/a/b/ a.rs",
        ],
    );
}

#[test]
fn deep_nesting_ends_early() {
    all(Run, &[&"$(".repeat(50_000), &"find -exec ".repeat(50_000)]);
    let nested = format!("{}ls{}", "$(".repeat(5_000), ")".repeat(5_000));
    all(Run, &[&nested]);
}

#[test]
fn malformed_commands_never_panic() {
    let pieces = [
        "cat", "<<E", "|", ")", "(", "\n", ";", "&", ">", "<", "$(", "`", "\"", "'", "\\", "E",
        "é", "case", "-c", "bash", "[[", "]]",
    ];
    for a in pieces {
        for b in pieces {
            for c in pieces {
                for d in pieces {
                    effect(&format!("{a} {b}{c} {d}\nE\n"));
                }
            }
        }
    }
    all(Look, &["cat <<E | b)\nx\nE\n"]);
}
