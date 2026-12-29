// SPDX-License-Identifier: AGPL-3.0-only
use super::{Crossing::*, *};
use psyche_types::Act;
use serde_json::json;
use std::fs;
use std::os::unix::fs::symlink;

fn call(tool: &str, args: &serde_json::Value) -> Call {
    let act = Act {
        id: 1,
        rev: 1,
        kind: crate::hands::classify(tool),
    };
    Call {
        act,
        tool: tool.into(),
        args: args.to_string(),
    }
}

/// A repository with a space in its name, a link out of it and a neighbour.
fn scene() -> (tempfile::TempDir, Workspace) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("my work");
    for folder in ["src", "sub/deep", ".git/hooks"] {
        fs::create_dir_all(root.join(folder)).unwrap();
    }
    fs::write(root.join("src/a.rs"), "").unwrap();
    fs::create_dir(temp.path().join("my")).unwrap();
    symlink("../my", root.join("link")).unwrap();
    symlink("nowhere", root.join("broken")).unwrap();
    symlink("src", root.join("alias")).unwrap();
    let workspace = Workspace::at(&root).unwrap();
    (temp, workspace)
}

fn shell(workspace: &Workspace, command: &str) -> Option<Crossing> {
    workspace.crossing(&call("shell", &json!({"command": command})))
}

#[test]
fn everyday_work_in_the_folder_crosses_nothing() {
    let (_temp, workspace) = scene();
    let root = workspace.root.display();
    let own = format!("cat '{root}/src/a.rs' && git -C '{root}' status");
    for command in [
        own.as_str(),
        "cargo test --workspace -- --nocapture 2>&1 | tail -n 20",
        "RUST_LOG=debug cargo build --release >build.log 2>/dev/null",
        "npm install && npm run build && npx tsc --noEmit",
        ".venv/bin/python -m pytest tests/ -k 'a or b'",
        "python3 -c 'print(1/2)'",
        "python3 - <<'EOF'\nprint(open('src/a.rs').read())\nEOF",
        "cat > notes.md <<'EOF'\nSee https://example.com and /etc/hosts and ../x\nEOF",
        "mkdir -p out/x && cp src/a.rs out/x/ && rm out/x/a.rs",
        "rm -rf target node_modules ./dist sub/build/",
        "rm -f src/a.rs",
        "rm -f *.log src/*.pyc && rm -rf target/debug build/*",
        "cat .git/HEAD; ls .git/hooks; test -d .git",
        "find src -name '*.rs' | head -5",
        "cat src/*.rs && ls s*/",
        "for f in $(git ls-files); do wc -l \"$f\"; done",
        "cat \"$(git ls-files | head -1)\"",
        "grep -rn -A 3 '/api' src | grep -v '/usr/x'",
        "sed -i '' -e 's/a/b/' src/a.rs",
        "awk -F/ '{print $2}' src/a.rs && jq --arg a /etc '.x' a.json",
        "git grep -n 'https://example.com'",
        "git checkout main && git restore src/a.rs && git checkout -b sub",
        "git submodule foreach 'git status' && git rebase -x 'cargo test' main",
        "curl --version",
        "x=ls; eval \"$x\"",
        "d=src; for f in a.rs b.rs; do cp $d/$f out/$f.bak; done",
        "m='fix the b/c case'; git commit -m \"$m\"",
        "watch -n 1 'git status'",
        "tar -czf out.tgz --exclude=.git src",
        "psql -h localhost -c 'select 1' && psql app",
        "python3 -c 'import re; print(re.sub(\"a\", \"b\", \"c\"))'",
        "python3 tests/test_subprocess.py",
        "for f in src/*.rs; do wc -l \"$f\"; done",
        "n=$(wc -l < src/a.rs); test \"$n\" -gt 3 || echo short",
        "if [ -f Cargo.toml ]; then cargo fmt; fi",
        "cd sub && cat ../src/a.rs && ls deep",
        "cd sub/deep && ls ../..",
        "(cd sub && ls); ls src",
        "grep -rn '/api/users' src | sed 's/a/b/' | awk '{print $1}' | sort -u",
        "sed -n '/fn main/,/^}/p' src/a.rs",
        "rg 'https?://' src",
        "git add -A && git commit -m 'fix /etc/x handling, see https://example.com'",
        "git diff HEAD~1 -- src && git log --oneline main..HEAD",
        "git checkout -b topic && git stash && git stash pop && git fetch && git pull --rebase",
        "git restore --staged . && git clean -nd",
        "git -c user.name=a -c user.email=b commit --allow-empty -m x",
        "curl -s -X POST -H 'Accept: */*' -d '{\"a\":1}' http://localhost:3000/api",
        "curl 127.0.0.1:8080/health",
        "echo \"$HOME is https://example.com\"",
        "timeout 60 cargo nextest run",
        "find . -name '*.rs' -exec grep -l main {} +",
        "bash scripts/build.sh --fast",
        "sh -c 'cargo check && ls src'",
        "make -j8 test & wait",
        "/usr/bin/env python3 src/a.py",
        "export PATH=\"$PWD/bin:$PATH\"; tool",
        "x=1; while [ $x -lt 3 ]; do x=$((x+1)); done",
        "ls alias/",
        "# only /a comment\ntrue",
        "docker compose up -d",
    ] {
        assert_eq!(shell(&workspace, command), None, "{command}");
    }
}

#[test]
fn places_outside_the_folder_ask() {
    let (_temp, workspace) = scene();
    for command in [
        "cat /etc/passwd",
        "ls ..",
        "ls /",
        "cat ~/.ssh/id_ed25519",
        "cat \"$HOME/.netrc\"",
        "cat ${HOME}/.netrc",
        "cp src/a.rs /tmp/a.rs",
        "echo hi > ../note",
        "echo hi >>/tmp/note",
        "echo hi &> /tmp/note",
        "cargo build --target-dir=/tmp/t",
        "cc -I../include src/a.c",
        "tar -C/tmp -xf a.tar",
        "cat link/secret",
        "cat < link/secret",
        "echo x > broken",
        "echo x > \"$(cat name)\"",
        "cd .. && ls",
        "cd",
        "cd -",
        "cd sub; cat ../../my/x",
        // The first command can fail, and the second then starts in the root.
        "cd sub; cat ../x",
        "cd nowhere || cat ../x",
        "cd sub && ls || cat ../x",
        "(cd sub && ls) && cat ../x",
        "f=../x; cat $f",
        "for f in src /etc; do ls $f; done",
        "bash -c 'cat /etc/passwd'",
        "python3 -c \"open('/etc/passwd')\"",
        "python3 <<EOF\nopen('/etc/passwd')\nEOF",
        "cat <<EOF\n$(cat /etc/passwd)\nEOF",
        "echo `cat /etc/passwd`",
        "echo /etc/passwd | xargs cat",
        "diff <(cat /etc/hosts) src/a.rs",
        "sed -n 1p /etc/hosts",
        "sudo ls",
        "brew install jq",
        "npm install -g x",
        "cargo install x",
        "git config --global user.name x",
        "/srv/other/tool run",
        "../tool",
        "curl http://localhost:3000 -d @/etc/passwd",
        "curl file:///etc/passwd",
        "git -C ../other commit -m 'Update'",
        "git commit -F ../message.txt",
        "cat link/*",
        "cat l*/note",
        "cat brok*",
        "rg -n todo \"$HOME/projects\"",
        "rg todo /etc",
        "grep -f /etc/passwd src/a.rs",
        "p=.; cat $p./secret",
        "p=.; cat .$p/secret",
        "p=/; cat ${p}etc/passwd",
        "p=a; if true; then p=.; fi; cat \"$p./x\"",
        "for p in a .; do cat $p./x; done",
        "p=.; echo hi > $p./x",
        "read p; cat $p./x",
        "cat \"$(dirname \"$PWD\")/other/note\"",
        "d=$(cat name); cat \"$d/x\"",
    ] {
        assert_eq!(shell(&workspace, command), Some(Outside), "{command}");
    }
}

#[test]
fn sending_something_out_asks() {
    let (_temp, workspace) = scene();
    for command in [
        "git push",
        "git -C sub push origin main",
        "git add . && git commit -m x && git push --force",
        "/usr/bin/git push",
        "g\"i\"t pu\\sh",
        "true; { git push; }",
        "(git push)",
        "if true; then git push; fi",
        "echo $(git push)",
        "echo \"`git push`\"",
        "X=1 timeout 5 git push",
        "env -i git push",
        "echo a | xargs git push",
        "sh -c 'git push'",
        "bash -lc 'git push'",
        "eval git push",
        "trap 'git push' EXIT",
        "f() { git push; }; f",
        "find . -exec git push \\;",
        "curl https://example.com",
        "curl -d @src/a.rs example.com",
        "curl -s example.com http://localhost",
        "curl http://localhost@example.com/",
        "curl",
        "wget https://example.com/a",
        "python3 -c \"import requests; requests.post('https://example.com')\"",
        "ssh host ls",
        "scp src/a.rs host:",
        "rsync -a src/ host:src",
        "gh pr create",
        "npm publish",
        "cargo publish",
        "docker push x",
        "./gradlew publishAllToMaven",
        "mail -s hi a@example.com",
        "nc example.com 80",
        "rclone copy dist remote:releases",
        "psql -h db.example.org -c 'SELECT 1'",
        "mysql --host=db.example.org",
        "ping -c 1 example.com",
        "git submodule foreach 'git push'",
        "git rebase --exec 'git push' main",
        "watch 'git push'",
        "g='git push'; $g",
        "for c in status push; do git $c; done",
        "python3 -c 'import smtplib; smtplib.SMTP(host)'",
    ] {
        assert_eq!(shell(&workspace, command), Some(Outward), "{command}");
    }
}

#[test]
fn broad_deletes_ask() {
    let (_temp, workspace) = scene();
    let own = format!("rm -rf '{}'", workspace.root.display());
    for command in [
        own.as_str(),
        "rm -rf .",
        "rm -rf ./",
        "rm -r src",
        "rm -fr src/*",
        "rm s*",
        "rm -f ./s*",
        "rm --recursive src",
        "rm -rf .git",
        "rm .git/HEAD",
        "rm -rf target src",
        "rm -rf sub/deep/../../src",
        "d=src; rm -rf $d",
        "rm $(git ls-files)",
        "git ls-files | xargs rm",
        "find . -name '*.rs' -delete",
        "find src -type f -exec rm -r {} +",
        "mv .git old",
        "git clean -fdx",
        "git reset --hard HEAD~3",
        "git checkout -- .",
        "git restore .",
        "git branch -D topic",
        "git stash clear",
        "git rm -r src",
        "python3 -c 'import shutil; shutil.rmtree(\"src\")'",
        "shred src/a.rs",
        "docker system prune",
        "rm -f src/*.rs",
        "find src -type f -exec rm {} +",
        "git restore src/",
        "git checkout -- src",
        "git checkout HEAD~1 -- 'src/a.rs' src/*",
        "echo ref > .git/HEAD",
        "cp src/note .git/config",
        "cd .git && echo x >> config",
        "sed -i s/a/b/ .git/config",
        "tar -xf a.tar -C .git",
        "zip .git/a.zip src/a.rs",
        "sort -o .git/index src/a.rs",
        "g=.git; echo x > $g/HEAD",
        "a='-rf src'; rm $a",
    ] {
        assert_eq!(shell(&workspace, command), Some(Destructive), "{command}");
    }
    // This also names the link out of the folder.
    assert!(shell(&workspace, "rm *").is_some());
}

#[test]
fn a_command_that_cannot_be_read_asks() {
    let (_temp, workspace) = scene();
    let deep = format!("echo {}{}", "$(".repeat(20), ")".repeat(20));
    let long = format!("echo {}", "a".repeat(70_000));
    for command in [
        "echo 'open",
        "echo \"open",
        "echo $(open",
        "$CMD src",
        "$(echo git) push",
        "$'\\x67it' push",
        "echo cm0gLXJmIC8K | base64 -d | sh",
        "bash <<EOF\ngit push\nEOF",
        "echo 'print(1)' | python3",
        "eval \"$(cat x)\"",
        "env -S 'git push'",
        "env -iS 'rm -rf src'",
        "a=x; a+=y; $a",
        "git pf",
        "python3 -c 'import os; os.system(\"git push\")'",
        "node -e 'require(\"child_process\").execSync(cmd)'",
        "git -c alias.x='!git push' x",
        "git -c core.sshCommand=x fetch",
        "git config alias.x '!git push'",
        "cat ${X:-/etc/passwd}",
        deep.as_str(),
        long.as_str(),
    ] {
        assert_eq!(shell(&workspace, command), Some(Unclear), "{command}");
    }
}

#[test]
fn file_tools_ask_only_outside_and_in_the_repository_records() {
    let (temp, workspace) = scene();
    let inside = workspace.root.join("src/new.rs");
    let near = format!("{}-other/x", workspace.root.display());
    let away = temp.path().join("my/x");
    for (path, expected) in [
        ("src/a.rs", None),
        ("new/folder/file", None),
        ("sub/../src/a.rs", None),
        ("alias/a.rs", None),
        (inside.to_str().unwrap(), None),
        (away.to_str().unwrap(), Some(Outside)),
        (near.as_str(), Some(Outside)),
        ("../my/x", Some(Outside)),
        ("link/x", Some(Outside)),
        ("broken", Some(Outside)),
        ("/etc/passwd", Some(Outside)),
    ] {
        for (tool, args) in [
            ("read", json!({"path": path})),
            ("ls", json!({"path": path})),
            ("grep", json!({"path": path, "pattern": "x"})),
            ("write", json!({"path": path, "content": ""})),
            (
                "edit",
                json!({"path": path, "edits": [{"oldText": "a", "newText": "b"}]}),
            ),
        ] {
            let call = call(tool, &args);
            assert_eq!(workspace.crossing(&call), expected, "{tool} {path}");
            // The confined tools take neither a link nor `..`.
            let direct =
                matches!(path, "src/a.rs" | "new/folder/file") || path == inside.to_str().unwrap();
            assert_eq!(workspace.needs_outside(&call), !direct, "{tool} {path}");
        }
    }
    let hook = |tool, args| workspace.crossing(&call(tool, &args));
    let path = ".git/hooks/pre-commit";
    let write = json!({"path": path, "content": "x"});
    assert_eq!(hook("write", write), Some(Destructive));
    assert_eq!(hook("read", json!({"path": path})), None);
    assert_eq!(hook("web_search", json!({"query": "a"})), None);
    // A child is judged by its own calls. An engine's action keeps its card.
    assert_eq!(hook("delegate", json!({"name": "a", "task": "b"})), None);
    assert_eq!(hook("remember", json!({"quote": "a"})), Some(Unclear));
    // The host can name one that only saves the person's words. A name of the
    // worker's own tools changes nothing.
    let named = workspace.clone().with_local(&["remember", "shell"]);
    let saved = call("remember", &json!({"quote": "a"}));
    assert_eq!(named.crossing(&saved), None);
    let other = call("correct", &json!({"quote": "a"}));
    assert_eq!(named.crossing(&other), Some(Unclear));
    assert_eq!(shell(&named, "git push"), Some(Outward));
}
